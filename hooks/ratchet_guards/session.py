from __future__ import annotations

import contextlib
import contextvars
import json
import os
import re
import stat
import sys
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING

from ratchet_guards.early import PLUGIN_RECORD, git_common_dir

if TYPE_CHECKING:
    from collections.abc import Generator
    from types import ModuleType

    import plugin_pin

PLUGIN_ROOT = Path(__file__).resolve().parents[2]
_SCRIPTS_DIR = str(PLUGIN_ROOT / "scripts")

BINDING = Path("docs/process/binding.md")
THRESHOLDS_FILE = Path("quality/thresholds.toml")
INSTRUCTION_FILES = ("AGENTS.md", "CLAUDE.md")
STANZA = "ratchet:method"
METHOD_SKILL = Path("skills/method/SKILL.md")
STANCE_HEADING = "## The stance"
STANCE_BUDGET_BYTES = 700
SUBAGENT_EVENT = "SubagentStart"

IGNORE_FILE = Path(".ratchet-ignore")

SAFETY_MODE = (
    "Ratchet Safety: active for {root} (protecting git history, default branch, and harness "
    "files; add `.ratchet-ignore` to silence, or run `/ratchet:init` to adopt Ratchet Method)."
)
NO_BINDING = (
    "Ratchet Method (unbound; Ratchet Safety active): {root} names the method in AGENTS.md "
    "but has no docs/process/binding.md, so no gate is bound yet. Load ratchet:method and ask "
    "the owner to run /ratchet:adopt before building; until then, say in your first reply that "
    "nothing checks the code."
)
ADOPTED = (
    "Ratchet Method: {root} is on the method. Load the ratchet:method skill before any work; the "
    "binding's `check` entry point is the gate, and a denied edit is a dispute, not a puzzle."
)
NOT_PINNED = (
    "Ratchet: this session runs the plugin at {plugin}, which is not the release "
    "docs/process/binding.md pins, so the local gates will not run from it."
)
ROUTE_SCRIPT = Path("scripts/route.py")
ROUTE_TIMEOUT = 5
NEXT = "Next, for the owner to type: {command}. Why: {why}. Then: {then}."
VERSIONS_ENV = "RATCHET_VERSIONS_DIR"
VERSIONS_DIR = Path(".ratchet/versions")
SAFE_VERSION = re.compile(r"^[0-9A-Za-z._-]+$")
Runner = Callable[[list[str]], str | None]

_tree_cache: contextvars.ContextVar[dict[Path, str | None] | None] = contextvars.ContextVar(
    "session_tree_cache", default=None
)


def _scripts_module(name: str) -> ModuleType:
    if _SCRIPTS_DIR not in sys.path:
        sys.path.insert(0, _SCRIPTS_DIR)
    import importlib  # noqa: PLC0415 # -- lazy script module import

    return importlib.import_module(name)


def _plugin_pin() -> ModuleType:
    return _scripts_module("plugin_pin")


@contextlib.contextmanager
def cached_trees() -> Generator[None, None, None]:
    if _tree_cache.get() is not None:
        yield
        return
    token = _tree_cache.set({})
    try:
        yield
    finally:
        _tree_cache.reset(token)


def _copy_tree_id(path: Path) -> str | None:
    cache = _tree_cache.get()
    if cache is not None and path in cache:
        return cache[path]
    tree = _plugin_pin().copy_tree_id(path)
    if cache is not None:
        cache[path] = tree
    return tree


def repository_root(path: Path) -> Path:
    return next((c for c in (path, *path.parents) if (c / ".git").exists()), path)


def common_directory(root: Path) -> Path | None:
    return git_common_dir(repository_root(root))


def run_route(argv: list[str]) -> str | None:
    import subprocess  # noqa: PLC0415 # -- only needed when invoking route.py

    try:
        completed = subprocess.run(  # noqa: S603 # -- the plugin's own script, a fixed argv
            argv, capture_output=True, text=True, check=False, timeout=ROUTE_TIMEOUT
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return completed.stdout if completed.returncode == 0 else None


def child_interpreter() -> list[str]:
    argv = [sys.executable]
    if sys.flags.ignore_environment:
        argv.append("-E")
    if sys.flags.no_user_site:
        argv.append("-s")
    return argv


def next_step(root: Path, plugin_root: Path = PLUGIN_ROOT, run: Runner = run_route) -> str:
    script = plugin_root / ROUTE_SCRIPT
    if not script.is_file():
        return ""
    if run is run_route and plugin_root == PLUGIN_ROOT:
        step = _scripts_module("route").decide(root, None, fast=True)
        return NEXT.format(command=step.command, why=step.why, then=step.then)
    output = run(
        [*child_interpreter(), str(script), "--root", str(root), "--offline", "--json", "--fast"]
    )
    if output is None:
        return ""
    try:
        parsed = json.loads(output)
    except ValueError:
        return ""
    if not isinstance(parsed, dict) or not all(
        isinstance(parsed.get(k), str) for k in ("command", "why", "then")
    ):
        return ""
    return NEXT.format(command=parsed["command"], why=parsed["why"], then=parsed["then"])


def names_method(root: Path) -> bool:
    for name in INSTRUCTION_FILES:
        path = root / name
        if path.is_file() and STANZA in path.read_text(encoding="utf-8", errors="replace"):
            return True
    return False


def stance(plugin_root: Path = PLUGIN_ROOT) -> str:
    path = plugin_root / METHOD_SKILL
    if not path.is_file():
        return ""
    text = path.read_text(encoding="utf-8", errors="replace")
    start = text.find(STANCE_HEADING)
    if start < 0:
        return ""
    body = text[start:]
    end = body.find("\n## ", len(STANCE_HEADING))
    return (body if end < 0 else body[:end]).strip()


def unpinned(root: Path, plugin_root: Path) -> str:
    binding = root / BINDING
    pin = _plugin_pin().pinned(binding.read_text(encoding="utf-8", errors="replace"))
    if pin is None or pin.tree is None or _copy_tree_id(plugin_root) == pin.tree:
        return ""
    common = common_directory(root)
    if (
        common is not None and _kept_pinned(common / PLUGIN_RECORD, binding, plugin_root)
    ) or find_cached_pin(pin) is not None:
        return ""
    return NOT_PINNED.format(plugin=plugin_root)


def _int_ceiling(table: dict[str, object], key: str, legacy: str = "") -> int | None:
    raw = table[key] if key in table else table.get(legacy)
    return raw if isinstance(raw, int) and not isinstance(raw, bool) and raw >= 0 else None


def change_size_note(root: Path) -> str:
    thresholds = root / THRESHOLDS_FILE
    if not thresholds.is_file():
        return ""
    raw = thresholds.read_text(encoding="utf-8", errors="replace")
    if "ceilings" not in raw:
        return ""
    import tomllib  # noqa: PLC0415 # -- only needed when ceilings are configured

    try:
        data = tomllib.loads(raw)
    except ValueError:
        return ""
    ceilings = data.get("ceilings")
    table = ceilings.get("change") if isinstance(ceilings, dict) else None
    if not isinstance(table, dict):
        return ""
    metrics = (
        (_int_ceiling(table, "decision_points"), "added decision points"),
        (_int_ceiling(table, "architecture_parts"), "touched architecture parts"),
        (_int_ceiling(table, "product_lines", "lines"), "added product lines"),
        (_int_ceiling(table, "product_files", "files"), "product files"),
    )
    parts = [f"{limit} {label}" for limit, label in metrics if limit is not None]
    if not parts:
        return ""
    return (
        f"Change size (ADR 0124): soft escalation at {', '.join(parts)}. "
        "`change-size` never fails CI red on raw lines, files, decision points, or parts; "
        "changes past these ceilings route to owner merge (`merge: owner`) once `deployed`, "
        "while net-negative refactors and pre-`deployed` builds are exempt. "
        "Do not split, trim, or line-golf coherent work to chase raw line counts."
    )


def check_push_note(root: Path) -> str:
    justfile = root / "justfile"
    if not justfile.is_file() or not (root / ".github/workflows/ci.yml").is_file():
        return ""
    text = justfile.read_text(encoding="utf-8", errors="replace")
    if not _scripts_module("justfile_text").defines_recipe(text, "check-push"):
        return ""
    return (
        "Fast local loop (ADR 0113): this forge-backed repository defines `just check-push`. "
        "Run `just check-push` (which runs `tier0`, changed Tier-1 and Tier-2 tests, and "
        "`conformance`) before pushing, and let forge CI run sharded `mutation-changed`, "
        "`bite`, and `test-stability-changed` in parallel instead of duplicating them locally."
    )


def _antigravity_note() -> str:
    return str(_scripts_module("companions").antigravity_slug_note())


def message(
    cwd: Path,
    plugin_root: Path = PLUGIN_ROOT,
    run: Runner = run_route,
    *,
    antigravity: bool = False,
    subagent: bool = False,
) -> str | None:
    root = repository_root(cwd)
    if not (root / ".git").exists() or (root / IGNORE_FILE).is_file():
        return None
    if not names_method(root):
        return SAFETY_MODE.format(root=root)
    if not (root / BINDING).is_file():
        parts = [NO_BINDING.format(root=root)]
    else:
        parts = [
            ADOPTED.format(root=root),
            "" if subagent else unpinned(root, plugin_root),
            change_size_note(root),
            check_push_note(root),
            _antigravity_note() if antigravity else "",
            stance(plugin_root),
        ]
    if not subagent:
        parts.append(next_step(root, plugin_root, run))
    return "\n\n".join(part for part in parts if part)


def render(event: str, text: str, *, antigravity: bool = False) -> str:
    if antigravity:
        return json.dumps({"injectSteps": [{"systemMessage": {"systemMessage": text}}]})
    if event == SUBAGENT_EVENT:
        output = {"hookEventName": event, "additionalContext": text}
        return json.dumps({"hookSpecificOutput": output})
    return text


def _kept_pinned(record: Path, binding: Path, plugin_root: Path) -> bool:
    pin = _plugin_pin().pinned(binding.read_text(encoding="utf-8", errors="replace"))
    if pin is None or pin.tree is None or _copy_tree_id(plugin_root) == pin.tree:
        return False
    try:
        if not stat.S_ISREG(record.lstat().st_mode):
            return False
        existing = Path(record.read_text(encoding="utf-8", errors="replace").strip())
    except OSError:
        return False
    return existing.is_dir() and _copy_tree_id(existing) == pin.tree


def versions_directory() -> Path:
    configured = os.environ.get(VERSIONS_ENV, "").strip()
    return Path(configured) if configured else Path.home() / VERSIONS_DIR


def _safe_version(version: str | None) -> str | None:
    if version is None or version in (".", "..") or not SAFE_VERSION.fullmatch(version):
        return None
    return version


CACHE_SKIP = frozenset({".git", "__pycache__", ".in_use", ".orphaned_at"})
INSTALLED_PLUGIN_MARKERS = (
    (".gemini", "config", "plugins"),
    (".claude", "plugins", "cache"),
    (".codex", "plugins", "cache"),
    (".grok", "installed-plugins"),
)


def _is_installed_plugin_path(plugin_root: Path) -> bool:
    parts = plugin_root.parts
    return any(
        parts[index : index + len(marker)] == marker
        for marker in INSTALLED_PLUGIN_MARKERS
        for index in range(len(parts) - len(marker) + 1)
    )


def _copy_release_tree(source: Path, destination: Path) -> None:
    import shutil  # noqa: PLC0415 # -- only needed when staging a release copy

    def ignore(_directory: str, names: list[str]) -> set[str]:
        return {name for name in names if name in CACHE_SKIP}

    shutil.copytree(source, destination, symlinks=True, ignore=ignore)


def _is_cached_dir(path: Path) -> bool:
    return path.is_dir() and not path.is_symlink()


def _stage_release(plugin_root: Path, base: Path, target: Path) -> Path | None:
    import secrets  # noqa: PLC0415 # -- only needed when staging a release copy
    import shutil  # noqa: PLC0415 # -- only needed when staging a release copy

    if base.is_symlink():
        return None
    base.mkdir(parents=True, exist_ok=True)
    base.chmod(0o700)
    staging = base / f".staging-{os.getpid()}-{secrets.token_hex(4)}"
    try:
        _copy_release_tree(plugin_root, staging)
        staging.rename(target)
    except OSError:
        shutil.rmtree(staging, ignore_errors=True)
        return target if _is_cached_dir(target) else None
    else:
        return target


def cache_release(plugin_root: Path, versions_dir: Path | None = None) -> Path | None:
    if (plugin_root / ".git").exists() and not _is_installed_plugin_path(plugin_root):
        return None
    version = _safe_version(_plugin_pin().version_of(plugin_root))
    if version is None:
        return None
    base = versions_dir if versions_dir is not None else versions_directory()
    target = base / version
    try:
        if _is_cached_dir(target):
            return target
        return _stage_release(plugin_root, base, target)
    except OSError:
        return None


def find_cached_pin(pin: plugin_pin.Pin | None, versions_dir: Path | None = None) -> Path | None:
    if pin is None or pin.tree is None:
        return None
    version = _safe_version(pin.version)
    if version is None:
        return None
    base = versions_dir if versions_dir is not None else versions_directory()
    candidate = base / version
    if not _is_cached_dir(candidate):
        return None
    return candidate if _copy_tree_id(candidate) == pin.tree else None


def record_plugin(cwd: Path, plugin_root: Path) -> None:
    with cached_trees():
        cache_release(plugin_root)
        common = common_directory(cwd)
        binding = repository_root(cwd) / BINDING
        if common is None or not binding.is_file():
            return
        record = common / PLUGIN_RECORD
        if _kept_pinned(record, binding, plugin_root):
            return
        target = plugin_root
        pin = _plugin_pin().pinned(binding.read_text(encoding="utf-8", errors="replace"))
        if (
            pin is not None
            and pin.tree is not None
            and _copy_tree_id(plugin_root) != pin.tree
            and (cached := find_cached_pin(pin)) is not None
        ):
            target = cached
        from ratchet_guards import events  # noqa: PLC0415 # -- only needed when writing record

        try:
            events.replace(record, f"{target}\n")
        except OSError:
            return


def main(root: Path, event: str, *, antigravity: bool = False) -> int:
    text = message(root, antigravity=antigravity, subagent=event == SUBAGENT_EVENT)
    if text:
        print(render(event, text, antigravity=antigravity))
    return 0
