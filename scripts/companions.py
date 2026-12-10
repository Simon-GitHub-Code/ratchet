#!/usr/bin/env python3
from __future__ import annotations

import argparse
import functools
import json
import os
import re
import shutil
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

REGISTRY = Path(__file__).resolve().with_name("companions.json")
OWNER = "owner"
AGENT = "agent"
DEFAULT_RUNTIMES = ("claude", "codex", "grok", "pi", "opencode", "antigravity")
_PATH_RUNTIMES = (
    (".gemini", "antigravity"),
    (".claude", "claude"),
    (".codex", "codex"),
    (".pi", "pi"),
    (".grok", "grok"),
    ("opencode", "opencode"),
)
_ENV_PREFIX_RUNTIMES = (
    ("ANTIGRAVITY_", "antigravity"),
    ("GEMINI_", "antigravity"),
    ("CODEX_", "codex"),
    ("PI_", "pi"),
    ("GROK_", "grok"),
    ("OPENCODE_", "opencode"),
)
_CLAUDE_ENV_KEYS = frozenset({"CLAUDECODE", "CLAUDE_CONFIG_DIR", "CLAUDE_PLUGIN_ROOT"})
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
USER_CONFIG_ENV = "RATCHET_USER_CONFIG"
USER_CONFIG_REL = Path(".ratchet/config.toml")
REPO_CONFIG_NAME = "ratchet.toml"
STAGE_ROLES = ("spec", "holdout", "write", "critic", "review", "fix", "ui")
LEGACY_TO_STAGE: dict[str, str] = {
    "architect": "spec",
    "codebase_design": "spec",
    "tdd": "write",
    "interrogate": "critic",
    "blast_radius": "critic",
    "benchmark_checklist": "critic",
    "code_review": "review",
    "diagnosing_bugs": "fix",
    "attack_the_premise": "fix",
    "ui_design": "ui",
}
STAGE_HINTS: tuple[tuple[str, tuple[str, ...]], ...] = (
    ("spec", ("spec", "architect", "design")),
    ("holdout", ("holdout", "acceptance")),
    ("write", ("write", "tdd", "implement")),
    ("critic", ("critic", "interrogate", "blast", "audit")),
    ("review", ("review",)),
    ("fix", ("fix", "debug", "diagnos")),
    ("ui", ("ui", "frontend")),
)
_USER_SKILL_DIRS = (
    ".claude/skills",
    ".gemini/skills",
    ".codex/skills",
    ".pi/agent/skills",
)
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


@dataclass(frozen=True, slots=True)
class ConfigLayer:
    path: Path | None = None
    preamble_files: tuple[str, ...] = ()
    preamble_lines: tuple[str, ...] = ()
    roles: tuple[tuple[str, tuple[str, ...]], ...] = ()
    playbooks: tuple[str, ...] = ()
    warnings: tuple[str, ...] = ()


@dataclass(frozen=True, slots=True)
class CompanionConfig:
    worker_preamble: str = ""
    preamble_lines: tuple[str, ...] = ()
    roles: dict[str, tuple[str, ...]] = field(default_factory=dict)
    explicit_user_roles: frozenset[str] = frozenset()
    playbooks: tuple[str, ...] = ()
    warnings: tuple[str, ...] = ()
    user_config: Path | None = None
    repo_config: Path | None = None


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


def _cached_root(cache_root: Path, plugin: str, marketplace: str) -> Path | None:
    if not marketplace:
        return None
    folder = cache_root / marketplace / plugin
    if not folder.is_dir():
        return None
    versions = [
        child for child in folder.iterdir() if child.is_dir() and (child / "skills").is_dir()
    ]
    return max(versions, key=_version_key) if versions else None


def _runtime_from_path(raw: str | Path | None) -> str | None:
    if not raw:
        return None
    parts = Path(raw).parts
    return next((runtime for marker, runtime in _PATH_RUNTIMES if marker in parts), None)


def detect_runtime(
    environ: Mapping[str, str] | None = None, *, script_root: Path | None = None
) -> str | None:
    env = os.environ if environ is None else environ
    resolved_script = REGISTRY.parent if script_root is None and environ is None else script_root
    from_path = _runtime_from_path(env.get("CLAUDE_PLUGIN_ROOT")) or _runtime_from_path(
        resolved_script
    )
    if from_path is not None:
        return from_path
    for prefix, runtime in _ENV_PREFIX_RUNTIMES:
        if any(key.startswith(prefix) for key in env):
            return runtime
    if any(key in _CLAUDE_ENV_KEYS or key.startswith("CLAUDE_CODE_") for key in env):
        return "claude"
    return None


def _runtime_candidates(base: Path, plugin: str, *, market: str, runtime: str) -> list[Path]:
    if runtime == "claude":
        found = _cached_root(base / ".claude/plugins/cache", plugin, market)
        return [found] if found is not None else []
    if runtime == "codex":
        found = _cached_root(base / ".codex/plugins/cache", plugin, market)
        return [
            *([found] if found is not None else []),
            base / ".codex/plugins" / plugin,
            base / ".codex/skills" / plugin,
        ]
    if runtime == "pi":
        return [
            base / ".pi/agent/extensions" / plugin,
            base / ".pi/agent/packages" / plugin,
            base / ".pi/agent/skills" / plugin,
            base / ".pi/plugins" / plugin,
        ]
    if runtime == "grok":
        found = _cached_root(base / ".grok/plugins/cache", plugin, market)
        return [
            base / ".grok/installed-plugins" / plugin,
            *([found] if found is not None else []),
            base / ".grok/plugins" / plugin,
        ]
    if runtime == "opencode":
        return [base / ".config/opencode/plugins" / plugin]
    return [base / ".gemini/config/plugins" / plugin]


def _runtime_order(
    runtime: str | None = None, environ: Mapping[str, str] | None = None
) -> tuple[str, ...]:
    active = runtime if runtime is not None else detect_runtime(environ)
    if active in DEFAULT_RUNTIMES:
        return (active, *(name for name in DEFAULT_RUNTIMES if name != active))
    return DEFAULT_RUNTIMES


def _scan_cache_plugins(cache_root: Path, found: dict[str, Path]) -> None:
    if not cache_root.is_dir():
        return
    for market in sorted(cache_root.iterdir()):
        if not market.is_dir():
            continue
        for plug_dir in sorted(market.iterdir()):
            if not plug_dir.is_dir() or plug_dir.name == "ratchet" or plug_dir.name in found:
                continue
            versions = [
                child
                for child in plug_dir.iterdir()
                if child.is_dir() and (child / "skills").is_dir()
            ]
            if versions:
                found[plug_dir.name] = max(versions, key=_version_key)


def _scan_flat_plugins(folder: Path, found: dict[str, Path]) -> None:
    if not folder.is_dir():
        return
    for child in sorted(folder.iterdir()):
        if (
            child.is_dir()
            and child.name != "ratchet"
            and child.name not in found
            and (child / "skills").is_dir()
        ):
            found[child.name] = child


def _scan_runtime_plugins(base: Path, runtime: str, found: dict[str, Path]) -> None:
    cache_dirs = {
        "claude": (base / ".claude/plugins/cache",),
        "codex": (base / ".codex/plugins/cache",),
        "grok": (base / ".grok/plugins/cache",),
    }
    flat_dirs = {
        "codex": (base / ".codex/plugins", base / ".codex/skills"),
        "pi": (
            base / ".pi/agent/extensions",
            base / ".pi/agent/packages",
            base / ".pi/agent/skills",
            base / ".pi/plugins",
        ),
        "grok": (base / ".grok/installed-plugins", base / ".grok/plugins"),
        "opencode": (base / ".config/opencode/plugins",),
        "antigravity": (base / ".gemini/config/plugins",),
    }
    for cache_dir in cache_dirs.get(runtime, ()):
        _scan_cache_plugins(cache_dir, found)
    for flat_dir in flat_dirs.get(runtime, ()):
        _scan_flat_plugins(flat_dir, found)


def discover_plugins(
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> dict[str, Path]:
    found: dict[str, Path] = (
        {name: chosen for name, chosen in overrides.items() if (chosen / "skills").is_dir()}
        if overrides
        else {}
    )
    base = home or Path.home()
    for name in _runtime_order(runtime, environ):
        _scan_runtime_plugins(base, name, found)
    return found


def plugin_root(
    plugin: str,
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> Path | None:
    if overrides and plugin in overrides:
        chosen = overrides[plugin]
        return chosen if (chosen / "skills").is_dir() else None
    base = home or Path.home()
    market = declared_plugins().get(plugin, "")
    for name in _runtime_order(runtime, environ):
        for candidate in _runtime_candidates(base, plugin, market=market, runtime=name):
            if (candidate / "skills").is_dir():
                return candidate
    return None


def installed_plugins(
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> frozenset[str]:
    return frozenset(
        plugin
        for plugin in declared_plugins()
        if plugin_root(plugin, home=home, overrides=overrides, runtime=runtime, environ=environ)
        is not None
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


def _uses_nested_slugs(root: Path, active: str | None) -> bool:
    return _is_antigravity_root(root) and active in (None, "antigravity")


def _nested_groups(root: Path) -> list[str]:
    skills_dir = root / "skills"
    return [
        child.name
        for child in sorted(skills_dir.iterdir())
        if child.is_dir()
        and any(
            grandchild.is_dir() and (grandchild / "SKILL.md").is_file()
            for grandchild in child.iterdir()
        )
    ]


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


def _match_renamed(role: Role, root: Path, *, nested: bool) -> Resolution:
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
    role_name: str,
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> Resolution:
    role = roles()[role_name]
    active = runtime if runtime is not None else detect_runtime(environ)
    root = plugin_root(role.plugin, home=home, overrides=overrides, runtime=active, environ=environ)
    if root is None:
        return Resolution(
            role=role.name,
            plugin=role.plugin,
            slug=None,
            kind=role.kind,
            text=role.fallback,
            installed=False,
        )
    nested = _uses_nested_slugs(root, active)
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
                nested=nested,
            ),
            drifted=bool(note),
            note=note,
        )
    return _match_renamed(role, root, nested=nested)


def ref(
    role_name: str,
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> str:
    return resolve(role_name, home=home, overrides=overrides, runtime=runtime, environ=environ).text


def _expand_path(raw: str, *, home: Path | None = None) -> Path:
    base = home or Path.home()
    if raw == "~":
        return base
    if raw.startswith("~/"):
        return base / raw[2:]
    return Path(raw).expanduser()


def user_config_path(
    *,
    home: Path | None = None,
    environ: Mapping[str, str] | None = None,
) -> Path:
    env = os.environ if environ is None else environ
    override = env.get(USER_CONFIG_ENV, "").strip()
    if override:
        return _expand_path(override, home=home)
    return (home or Path.home()) / USER_CONFIG_REL


def _string_list(value: object) -> tuple[str, ...]:
    if isinstance(value, str):
        cleaned = value.strip()
        return (cleaned,) if cleaned else ()
    if isinstance(value, list):
        return tuple(item.strip() for item in value if isinstance(item, str) and item.strip())
    return ()


def _parse_roles_table(raw: object) -> tuple[tuple[str, tuple[str, ...]], ...]:
    if not isinstance(raw, dict):
        return ()
    return tuple(
        (key.strip(), _string_list(val))
        for key, val in raw.items()
        if isinstance(key, str) and key.strip()
    )


def _load_config_layer(path: Path) -> ConfigLayer:
    if not path.is_file():
        return ConfigLayer()
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        return ConfigLayer(path=path, warnings=(f"{path}: unreadable TOML ({error})",))
    raw_comp = data.get("companions")
    comp: dict[str, object] = raw_comp if isinstance(raw_comp, dict) else {}
    files = (
        *_string_list(data.get("worker_preamble_files")),
        *_string_list(comp.get("worker_preamble_files")),
    )
    lines = (
        *_string_list(data.get("worker_preamble_lines")),
        *_string_list(comp.get("worker_preamble_lines")),
    )
    return ConfigLayer(
        path=path,
        preamble_files=files,
        preamble_lines=lines,
        roles=_parse_roles_table(comp.get("roles")),
        playbooks=_string_list(comp.get("playbooks")),
    )


def _is_skill_installed(
    skill: str,
    *,
    discovered: Mapping[str, Path],
    root: Path | None,
    home: Path | None,
) -> bool:
    cleaned = skill.strip().lstrip("/")
    if ":" in cleaned:
        parts = cleaned.split(":")
        plug_root = discovered.get(parts[0])
        return plug_root is not None and find_slug(plug_root, parts[-1]) is not None
    base = home or Path.home()
    local_dirs = [base / rel for rel in _USER_SKILL_DIRS]
    if root is not None:
        local_dirs = [root / ".agents/skills", root / ".claude/skills", *local_dirs]
    if any((folder / cleaned / "SKILL.md").is_file() for folder in local_dirs):
        return True
    return any(find_slug(plug_root, cleaned) is not None for plug_root in discovered.values())


def _resolve_preamble_layer(
    layer: ConfigLayer,
    *,
    base: Path,
    home: Path | None,
    record_missing: bool,
) -> tuple[list[str], list[str]]:
    lines: list[str] = []
    warnings: list[str] = []
    for raw in layer.preamble_files:
        expanded = _expand_path(raw, home=home)
        resolved = (expanded if expanded.is_absolute() else base / expanded).resolve(strict=False)
        if resolved.is_file():
            lines.append(f"Read {resolved} before anything else.")
        elif record_missing:
            warnings.append(f"missing worker preamble file: {resolved}")
    lines.extend(layer.preamble_lines)
    return lines, warnings


def _dedupe(items: Sequence[str]) -> tuple[str, ...]:
    seen: list[str] = []
    for item in items:
        if item not in seen:
            seen.append(item)
    return tuple(seen)


def _merge_roles(
    user_layer: ConfigLayer,
    repo_layer: ConfigLayer,
    *,
    discovered: Mapping[str, Path],
    root: Path | None,
    home: Path | None,
) -> tuple[dict[str, tuple[str, ...]], list[str]]:
    repo_roles = dict(repo_layer.roles)
    user_roles = dict(user_layer.roles)
    merged: dict[str, tuple[str, ...]] = {}
    warnings: list[str] = []
    for role_name in dict.fromkeys((*repo_roles, *user_roles)):
        from_user = role_name in user_roles
        raw_skills = user_roles[role_name] if from_user else repo_roles[role_name]
        kept: list[str] = []
        for skill in raw_skills:
            if _is_skill_installed(skill, discovered=discovered, root=root, home=home):
                kept.append(skill)
            elif from_user:
                warnings.append(f"uninstalled skill for role {role_name!r}: {skill}")
        if kept:
            merged[role_name] = _dedupe(kept)
    return merged, warnings


def resolve_config(
    *,
    root: Path | None = None,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    environ: Mapping[str, str] | None = None,
) -> CompanionConfig:
    u_path = user_config_path(home=home, environ=environ)
    user_layer = _load_config_layer(u_path)
    repo_layer = _load_config_layer(root / REPO_CONFIG_NAME) if root is not None else ConfigLayer()
    discovered = discover_plugins(home=home, overrides=overrides, environ=environ)
    user_lines, user_warnings = _resolve_preamble_layer(
        user_layer, base=u_path.parent, home=home, record_missing=True
    )
    repo_lines, _ = _resolve_preamble_layer(
        repo_layer,
        base=root if root is not None else Path.cwd(),
        home=home,
        record_missing=False,
    )
    preamble_lines = _dedupe((*user_lines, *repo_lines))
    merged_roles, role_warnings = _merge_roles(
        user_layer, repo_layer, discovered=discovered, root=root, home=home
    )
    playbooks = tuple(
        pb for pb in repo_layer.playbooks if root is not None and (root / pb).is_file()
    )
    return CompanionConfig(
        worker_preamble="\n".join(preamble_lines),
        preamble_lines=preamble_lines,
        roles=merged_roles,
        explicit_user_roles=frozenset(name for name, _ in user_layer.roles),
        playbooks=playbooks,
        warnings=(*user_layer.warnings, *repo_layer.warnings, *user_warnings, *role_warnings),
        user_config=user_layer.path,
        repo_config=repo_layer.path,
    )


def worker_preamble(
    *,
    root: Path | None = None,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    environ: Mapping[str, str] | None = None,
) -> str:
    return resolve_config(
        root=root, home=home, overrides=overrides, environ=environ
    ).worker_preamble


def stage_roles(
    *,
    root: Path | None = None,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    environ: Mapping[str, str] | None = None,
) -> dict[str, list[str]]:
    cfg = resolve_config(root=root, home=home, overrides=overrides, environ=environ)
    return {stage: list(cfg.roles[stage]) for stage in STAGE_ROLES if stage in cfg.roles}


def _match_stage_hint(slug: str) -> str | None:
    lowered = slug.lower()
    for stage, hints in STAGE_HINTS:
        if any(hint in lowered for hint in hints):
            return stage
    return None


def _suggest_stage_roles(
    discovered: Mapping[str, Path],
    *,
    home: Path | None,
    overrides: Mapping[str, Path] | None,
    runtime: str | None,
    environ: Mapping[str, str] | None,
) -> dict[str, list[str]]:
    suggestions: dict[str, list[str]] = {}
    for legacy_name, stage in LEGACY_TO_STAGE.items():
        res = resolve(legacy_name, home=home, overrides=overrides, runtime=runtime, environ=environ)
        if res.installed and res.slug is not None:
            suggestions.setdefault(stage, []).append(f"{res.plugin}:{res.slug}")
    for plug_name, plug_root in sorted(discovered.items()):
        for skill in scan_skills(plug_root):
            if skill.user_only:
                continue
            stage = _match_stage_hint(skill.slug)
            if stage is None:
                continue
            ident = f"{plug_name}:{skill.slug}"
            bucket = suggestions.setdefault(stage, [])
            if ident not in bucket:
                bucket.append(ident)
    return suggestions


def discover_snippet(
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> str:
    discovered = discover_plugins(home=home, overrides=overrides, runtime=runtime, environ=environ)
    if not discovered:
        return ""
    workers = [
        str(worker)
        for _name, plug_root in sorted(discovered.items())
        for worker in sorted(plug_root.rglob("worker.md"))
        if worker.is_file()
    ]
    suggestions = _suggest_stage_roles(
        discovered, home=home, overrides=overrides, runtime=runtime, environ=environ
    )
    lines: list[str] = []
    if workers:
        lines.append("worker_preamble_files = [")
        lines.extend(f"  {json.dumps(path)}," for path in workers)
        lines.append("]")
    if suggestions:
        if lines:
            lines.append("")
        lines.append("[companions.roles]")
        lines.extend(
            f"{stage} = {json.dumps(suggestions[stage])}"
            for stage in STAGE_ROLES
            if stage in suggestions
        )
    if not lines:
        names = ", ".join(sorted(discovered))
        lines.extend(
            [
                "[companions.roles]",
                f"# Discovered plugins ({names}); map skills to: {', '.join(STAGE_ROLES)}",
            ]
        )
    return "\n".join(lines) + "\n"


def pipeline_map(
    *,
    root: Path | None = None,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    runtime: str | None = None,
    environ: Mapping[str, str] | None = None,
) -> dict[str, str]:
    cfg = resolve_config(root=root, home=home, overrides=overrides, environ=environ)
    found: dict[str, str] = {}
    for name in PIPELINE_ROLES:
        if name in cfg.explicit_user_roles:
            found[name] = cfg.roles[name][0] if name in cfg.roles else ""
        elif name in cfg.roles:
            found[name] = cfg.roles[name][0]
        else:
            res = resolve(name, home=home, overrides=overrides, runtime=runtime, environ=environ)
            found[name] = res.text if res.installed and res.slug is not None else ""
    return found


def antigravity_slug_note(
    *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> str:
    examples: list[str] = []
    for plugin in sorted(declared_plugins()):
        root = plugin_root(plugin, home=home, overrides=overrides, runtime="antigravity")
        if root is None:
            continue
        groups = _nested_groups(root)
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


def config_payload(
    *,
    root: Path | None = None,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    environ: Mapping[str, str] | None = None,
) -> dict[str, object]:
    cfg = resolve_config(root=root, home=home, overrides=overrides, environ=environ)
    return {
        "worker_preamble": cfg.worker_preamble,
        "worker_preamble_lines": list(cfg.preamble_lines),
        "roles": {stage: list(cfg.roles[stage]) for stage in STAGE_ROLES if stage in cfg.roles},
        "all_roles": {name: list(skills) for name, skills in sorted(cfg.roles.items())},
        "pipeline": pipeline_map(root=root, home=home, overrides=overrides, environ=environ),
        "playbooks": list(cfg.playbooks),
        "warnings": list(cfg.warnings),
        "user_config": str(cfg.user_config) if cfg.user_config is not None else None,
        "repo_config": str(cfg.repo_config) if cfg.repo_config is not None else None,
    }


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--require-installed", action="store_true")
    parser.add_argument("--json", action="store_true", dest="as_json")
    parser.add_argument("--preamble", action="store_true")
    parser.add_argument("--roles", action="store_true")
    parser.add_argument("--config", action="store_true")
    parser.add_argument("--discover", action="store_true")
    parser.add_argument("--home", type=Path)
    parser.add_argument("--root", type=Path)
    parser.add_argument("--plugin-dir", action="append", default=[])
    return parser


def _dispatch_query(
    options: argparse.Namespace,
    overrides: Mapping[str, Path],
) -> int | None:
    if options.preamble:
        text = worker_preamble(root=options.root, home=options.home, overrides=overrides)
        if text:
            print(text)
        return 0
    if options.roles:
        resolved_roles = resolve_config(
            root=options.root, home=options.home, overrides=overrides
        ).roles
        print(json.dumps({k: list(v) for k, v in sorted(resolved_roles.items())}, indent=2))
        return 0
    if options.config:
        payload = config_payload(root=options.root, home=options.home, overrides=overrides)
        print(json.dumps(payload, indent=2, sort_keys=True))
        return 0
    if options.discover:
        snippet = discover_snippet(home=options.home, overrides=overrides)
        if snippet:
            print(snippet, end="")
        return 0
    if options.as_json:
        cfg = resolve_config(root=options.root, home=options.home, overrides=overrides)
        resolved: dict[str, object] = {
            name: ref(name, home=options.home, overrides=overrides) for name in roles()
        }
        resolved["worker_preamble"] = cfg.worker_preamble
        resolved["roles"] = {k: list(v) for k, v in sorted(cfg.roles.items())}
        print(json.dumps(resolved, indent=2, sort_keys=True))
        return 0
    return None


def main(argv: list[str]) -> int:
    options = _build_parser().parse_args(argv[1:])
    try:
        overrides = parse_plugin_dirs(options.plugin_dir)
    except ValueError as error:
        print(f"companions: {error}", file=sys.stderr)
        return 2
    handled = _dispatch_query(options, overrides)
    if handled is not None:
        return handled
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
