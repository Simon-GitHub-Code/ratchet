import json
import os
import re
import secrets
import shutil
import stat
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path

from ratchet_guards import events
from ratchet_guards.hook import PLUGIN_ROOT, common_directory, repository_root

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import change_size
import companions
import justfile_text
import plugin_pin

BINDING = Path("docs/process/binding.md")
INSTRUCTION_FILES = ("AGENTS.md", "CLAUDE.md")
STANZA = "ratchet:method"
METHOD_SKILL = Path("skills/method/SKILL.md")
STANCE_HEADING = "## The stance"
SUBAGENT_EVENT = "SubagentStart"

IGNORE_FILE = Path(".ratchet-ignore")

NO_STANZA = (
    "Ratchet: {root} names no method. No Ratchet gates run here — explore or prototype freely, "
    "or add `.ratchet-ignore` to quiet this note; when ready to put this repository on the "
    "method, the owner can run /ratchet:init and /ratchet:adopt."
)
NO_BINDING = (
    "Ratchet: {root} names the method in AGENTS.md but has no docs/process/binding.md, so no gate "
    "is bound yet. Load ratchet:method and ask the owner to run /ratchet:adopt before building; "
    "until then, say in your first reply that nothing checks the code."
)
ADOPTED = (
    "Ratchet: {root} is on the method. Load the ratchet:method skill before any work; the "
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


def run_route(argv: list[str]) -> str | None:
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
    output = run([*child_interpreter(), str(script), "--root", str(root), "--offline", "--json"])
    if output is None:
        return ""
    try:
        step = json.loads(output)
    except ValueError:
        return ""
    if not isinstance(step, dict) or not all(
        isinstance(step.get(k), str) for k in ("command", "why", "then")
    ):
        return ""
    return NEXT.format(command=step["command"], why=step["why"], then=step["then"])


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
    pin = plugin_pin.pinned((root / BINDING).read_text(encoding="utf-8", errors="replace"))
    if (
        pin is None
        or pin.tree is None
        or plugin_pin.copy_tree_id(plugin_root) == pin.tree
        or find_cached_pin(pin) is not None
    ):
        return ""
    return NOT_PINNED.format(plugin=plugin_root)


def change_size_note(root: Path) -> str:
    limits = change_size.ceilings(root)
    pairs = (
        (limits.product_lines, limits.product_lines_hard, "added hand-written product lines"),
        (limits.product_files, limits.product_files_hard, "product files"),
    )
    parts = [
        f"{soft} autonomous / {hard} hard {label}"
        for soft, hard, label in pairs
        if soft is not None and hard is not None and hard > soft
    ]
    if not parts:
        return ""
    return (
        f"Change size (ADR 0104): {', '.join(parts)}. "
        "Do not split, trim, or refuse coherent work to stay under the autonomous ceiling; "
        "changes between autonomous and hard pass change-size with a warning and route to "
        "owner merge."
    )


def check_push_note(root: Path) -> str:
    justfile = root / "justfile"
    if not justfile.is_file() or not (root / ".github/workflows/ci.yml").is_file():
        return ""
    text = justfile.read_text(encoding="utf-8", errors="replace")
    if not justfile_text.defines_recipe(text, "check-push"):
        return ""
    return (
        "Fast local loop (ADR 0113): this forge-backed repository defines `just check-push`. "
        "Run `just check-push` (which runs `tier0`, changed Tier-1 and Tier-2 tests, and "
        "`conformance`) before pushing, and let forge CI run sharded `mutation-changed`, "
        "`bite`, and `test-stability-changed` in parallel instead of duplicating them locally."
    )


def message(
    cwd: Path,
    plugin_root: Path = PLUGIN_ROOT,
    run: Runner = run_route,
    *,
    antigravity: bool = False,
) -> str | None:
    root = repository_root(cwd)
    if not (root / ".git").exists() or (root / IGNORE_FILE).is_file():
        return None
    if not names_method(root):
        parts = [NO_STANZA.format(root=root)]
    elif not (root / BINDING).is_file():
        parts = [NO_BINDING.format(root=root)]
    else:
        parts = [
            ADOPTED.format(root=root),
            unpinned(root, plugin_root),
            change_size_note(root),
            check_push_note(root),
            companions.antigravity_slug_note() if antigravity else "",
            stance(plugin_root),
        ]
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
    pin = plugin_pin.pinned(binding.read_text(encoding="utf-8", errors="replace"))
    if pin is None or pin.tree is None or plugin_pin.copy_tree_id(plugin_root) == pin.tree:
        return False
    try:
        if not stat.S_ISREG(record.lstat().st_mode):
            return False
        existing = Path(record.read_text(encoding="utf-8", errors="replace").strip())
    except OSError:
        return False
    return existing.is_dir() and plugin_pin.copy_tree_id(existing) == pin.tree


def versions_directory() -> Path:
    configured = os.environ.get(VERSIONS_ENV, "").strip()
    return Path(configured) if configured else Path.home() / VERSIONS_DIR


def _safe_version(version: str | None) -> str | None:
    if version is None or version in (".", "..") or not SAFE_VERSION.fullmatch(version):
        return None
    return version


CACHE_SKIP = frozenset({".git", "__pycache__", ".in_use", ".orphaned_at"})


def _copy_release_tree(source: Path, destination: Path) -> None:
    def ignore(_directory: str, names: list[str]) -> set[str]:
        return {name for name in names if name in CACHE_SKIP}

    shutil.copytree(source, destination, symlinks=True, ignore=ignore)


def _is_cached_dir(path: Path) -> bool:
    return path.is_dir() and not path.is_symlink()


def _stage_release(plugin_root: Path, base: Path, target: Path) -> Path | None:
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
    if (plugin_root / ".git").exists():
        return None
    version = _safe_version(plugin_pin.version_of(plugin_root))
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
    return candidate if plugin_pin.copy_tree_id(candidate) == pin.tree else None


def record_plugin(cwd: Path, plugin_root: Path) -> None:
    cache_release(plugin_root)
    common = common_directory(cwd)
    binding = repository_root(cwd) / BINDING
    if common is None or not binding.is_file():
        return
    record = common / events.PLUGIN_RECORD
    if _kept_pinned(record, binding, plugin_root):
        return
    target = plugin_root
    pin = plugin_pin.pinned(binding.read_text(encoding="utf-8", errors="replace"))
    if (
        pin is not None
        and pin.tree is not None
        and plugin_pin.copy_tree_id(plugin_root) != pin.tree
        and (cached := find_cached_pin(pin)) is not None
    ):
        target = cached
    try:
        events.replace(record, f"{target}\n")
    except OSError:
        return


def main(root: Path, event: str, *, antigravity: bool = False) -> int:
    text = message(root, antigravity=antigravity)
    if text:
        print(render(event, text, antigravity=antigravity))
    return 0
