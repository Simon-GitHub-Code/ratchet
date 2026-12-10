import contextlib
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

from ratchet_guards.early import MANIFEST_CACHE, git_common_dir
from ratchet_guards.manifest import MANIFEST_PATH
from ratchet_guards.refs import LOCAL, REMOTE_HEAD, TRACKING

Git = Callable[[Path, Sequence[str]], str | None]
GIT_TIMEOUT_SECONDS = 5
FALLBACK_BRANCHES = (*TRACKING, *LOCAL)
_LAST_HELD = ("-c", "log.follow=false", "log", "-1", "--format=%H", "--diff-filter=AM")


@dataclass(frozen=True, slots=True)
class Committed:
    text: str
    gone: bool = False


def run_git(cwd: Path, args: Sequence[str]) -> str | None:
    import subprocess  # noqa: PLC0415 # -- only needed when querying git

    try:
        completed = subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
            ["git", "-C", str(cwd), *args],  # noqa: S607 # -- git is resolved from PATH on purpose
            capture_output=True,
            text=True,
            timeout=GIT_TIMEOUT_SECONDS,  # pragma: no mutate # -- only bounds a hung git
            check=False,  # pragma: no mutate # -- a failure returns None either way
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return completed.stdout.strip() if completed.returncode == 0 else None


_MOVING = "checkout: moving from "


def _read_cache(path: Path, ref: str, oid: str) -> tuple[bool, Committed | None]:
    import json  # noqa: PLC0415 # -- only needed when checking manifest cache

    try:
        raw: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False, None
    if not isinstance(raw, dict) or raw.get("ref") != ref or raw.get("oid") != oid:
        return False, None
    present = raw.get("present")
    if not isinstance(present, bool):
        return False, None
    if not present:
        return True, None
    text = raw.get("text")
    gone = raw.get("gone")
    if isinstance(text, str) and isinstance(gone, bool):
        return True, Committed(text, gone=gone)
    return False, None


def _write_cache(path: Path, ref: str, oid: str, *, found: Committed | None) -> None:
    import json  # noqa: PLC0415 # -- only needed on cache miss

    from ratchet_guards import events  # noqa: PLC0415 # -- only needed on cache miss

    payload = {
        "ref": ref,
        "oid": oid,
        "present": found is not None,
        "text": found.text if found is not None else None,
        "gone": found.gone if found is not None else False,
    }
    with contextlib.suppress(OSError):
        events.replace(path, json.dumps(payload, sort_keys=True) + "\n")


def _main_worktree_branches(checkout: Path, git: Git) -> list[str]:
    listed = git(checkout, ["worktree", "list", "--porcelain"])
    first = (listed or "").split("\n\n", 1)[0].splitlines()
    path = next((ln.removeprefix("worktree ") for ln in first if ln.startswith("worktree ")), "")
    current = next((ln.removeprefix("branch ") for ln in first if ln.startswith("branch ")), "")
    log = git(Path(path), ["log", "-g", "--format=%gs", "HEAD"]) if path else None
    moves = [line for line in reversed((log or "").splitlines()) if line.startswith(_MOVING)]
    previous = [line.removeprefix(_MOVING).rpartition(" to ")[0] for line in moves]
    return [*(f"refs/heads/{name}" for name in previous), *([current] if current else [])]


def _first_existing(checkout: Path, refs: Sequence[str], git: Git) -> tuple[str, str] | None:
    for ref in refs:
        oid = git(checkout, ["show-ref", "--verify", "--hash", ref])
        if oid:
            return ref, oid
    return None


def _fixed(checkout: Path, git: Git) -> tuple[str, str] | None:
    remote_head = git(checkout, ["symbolic-ref", REMOTE_HEAD])
    return _first_existing(
        checkout, [*([remote_head] if remote_head else []), *FALLBACK_BRANCHES], git
    )


def _default_branch_oid(checkout: Path, git: Git) -> tuple[str, str] | None:
    return _fixed(checkout, git) or _first_existing(
        checkout, _main_worktree_branches(checkout, git), git
    )


def default_branch(checkout: Path, git: Git = run_git) -> str | None:
    resolved = _default_branch_oid(checkout, git)
    return None if resolved is None else resolved[0]


def anchored_on_reflog(checkout: Path, git: Git = run_git) -> bool:
    return (
        _fixed(checkout, git) is None
        and _first_existing(checkout, _main_worktree_branches(checkout, git), git) is not None
    )


def _cache_disabled(common: Path) -> bool:
    replace_dir = common / "refs" / "replace"
    if replace_dir.is_dir() and any(replace_dir.iterdir()):
        return True
    packed = common / "packed-refs"
    return packed.is_file() and " refs/replace/" in packed.read_text(
        encoding="utf-8", errors="replace"
    )


def committed_manifest(checkout: Path, git: Git = run_git) -> Committed | None:
    resolved = _default_branch_oid(checkout, git)
    if resolved is None:
        return None
    ref, oid = resolved
    cache_path: Path | None = None
    if git is run_git:
        common = git_common_dir(checkout)
        if common is not None and not _cache_disabled(common):
            cache_path = common / MANIFEST_CACHE
            hit, cached = _read_cache(cache_path, ref, oid)
            if hit:
                return cached
    text = git(checkout, ["show", f"{ref}:{MANIFEST_PATH}"])
    if text is not None:
        found: Committed | None = Committed(text)
    else:
        last = git(checkout, [*_LAST_HELD, ref, "--", MANIFEST_PATH])
        held = git(checkout, ["show", f"{last}:{MANIFEST_PATH}"]) if last else None
        found = None if held is None else Committed(held, gone=True)
    if cache_path is not None:
        _write_cache(cache_path, ref, oid, found=found)
    return found
