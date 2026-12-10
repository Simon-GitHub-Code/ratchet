from enum import Enum
from pathlib import Path, PurePosixPath

INSTRUCTION_NAMES = frozenset({"claude.md", "claude.local.md", "agents.md", "gemini.md"})
INSTRUCTION_DIRECTORY = ".claude"
INSTRUCTION_DIRECTORIES = frozenset(
    {INSTRUCTION_DIRECTORY, ".gemini", ".codex", ".grok", ".opencode", ".pi"}
)
INSTRUCTION_SUBDIRECTORIES = ((".agents", "playbooks"),)
WORKTREES = "worktrees"
WORKFLOWS = (".github", "workflows")
LOG_NAME = "ratchet-guard-events.jsonl"
PLUGIN_RECORD = "ratchet-plugin"
FEATURE_STARTS = "ratchet-feature-starts"
CI_WATCH_STATE = "ratchet-ci-watch.json"
MANIFEST_CACHE = ".ratchet-manifest-cache.json"
PLACEHOLDER = "_substitution_"
_GITDIR_PREFIX = "gitdir:"


def _resolve_git_pointer(base: Path, raw: str) -> Path | None:
    if not raw:
        return None
    target = Path(raw)
    if not target.is_absolute():
        target = (base / target).resolve()
    return target if target.is_dir() else None


def _gitdir_from_file(checkout: Path, marker: Path) -> Path | None:
    try:
        line = marker.read_text(encoding="utf-8", errors="replace").splitlines()[0].strip()
    except (OSError, IndexError):
        return None
    if not line.startswith(_GITDIR_PREFIX):
        return None
    return _resolve_git_pointer(checkout, line.removeprefix(_GITDIR_PREFIX).strip())


def git_common_dir(checkout: Path) -> Path | None:
    marker = checkout / ".git"
    if marker.is_dir():
        return marker
    if not marker.is_file():
        return None
    gitdir = _gitdir_from_file(checkout, marker)
    if gitdir is None:
        return None
    commondir = gitdir / "commondir"
    if not commondir.is_file():
        return gitdir
    try:
        rel = commondir.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None
    return _resolve_git_pointer(gitdir, rel) if rel else gitdir


class Kind(Enum):
    WORKFLOW = "This changes what GitHub runs with this repository's secrets, before any merge"
    INSTRUCTIONS = "This changes the instructions agents follow in this project, starting now"


def is_instruction(relative: str) -> bool:
    parts = tuple(part.lower() for part in PurePosixPath(relative).parts)
    if not parts:
        return False
    below = (
        part in INSTRUCTION_DIRECTORIES and parts[index + 1] != WORKTREES
        for index, part in enumerate(parts[:-1])
    )
    in_subdir = (
        parts[index : index + len(prefix)] == prefix
        for prefix in INSTRUCTION_SUBDIRECTORIES
        for index in range(len(parts) - len(prefix) + 1)
    )
    return (
        parts[-1] in {*INSTRUCTION_NAMES, *INSTRUCTION_DIRECTORIES} or any(below) or any(in_subdir)
    )


def kind_of(relative: str) -> Kind | None:
    parts = tuple(part.lower() for part in PurePosixPath(relative).parts)
    if (
        parts
        and parts[: len(WORKFLOWS)] == WORKFLOWS[: len(parts)]
        and len(parts) <= len(WORKFLOWS) + 1
    ):
        return Kind.WORKFLOW
    return Kind.INSTRUCTIONS if is_instruction(relative) else None
