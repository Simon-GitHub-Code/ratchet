from __future__ import annotations

import contextlib
import fcntl
import json
import os
import re
import shlex
import subprocess
import sys
import time
from collections.abc import Callable, Generator, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING

from ratchet_guards import events, shell
from ratchet_guards.early import CI_WATCH_STATE
from ratchet_guards.hook import PLUGIN_ROOT, repository_root
from ratchet_guards.refs import MAIN_BRANCHES

if TYPE_CHECKING:
    from collections.abc import Mapping

STATE_NAME = CI_WATCH_STATE
LOCK_SUFFIX = ".lock"
IGNORE_FILE = ".ratchet-ignore"
TTL_SECONDS = 7200.0
REGISTER_GRACE_SECONDS = 30.0
MAX_IN_PROGRESS_PROMPTS = 3
POST_TOOL_BUDGET_SECONDS = 8.0
STOP_BUDGET_SECONDS = 12.0
GH_TIMEOUT_SECONDS = 6.0
GIT_TIMEOUT_SECONDS = 2.0
PASSING_CONCLUSIONS = frozenset({"success", "skipped", "neutral"})
STOP_TERMINATION_OK = frozenset({"", "NO_TOOL_CALL"})
SHELL_TOOLS = frozenset({"Bash", "run_command", "run_terminal_command", "Shell"})
WRAPPERS = frozenset({"command", "env", "nohup", "nice", "time", "timeout", "stdbuf"})
WRAPPER_VALUE_FLAGS = frozenset({"-u", "-C", "--chdir", "-n", "-k", "-s", "-i", "-o", "-e"})
GIT_GLOBAL_VALUE_FLAGS = frozenset(
    {"-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"}
)
GIT_PUSH_SKIP_FLAGS = frozenset({"--delete", "-d", "--dry-run", "-n"})
GIT_PUSH_VALUE_FLAGS = frozenset({"-o", "--push-option", "--repo", "--receive-pack", "--exec"})
GH_DRAFT_FLAGS = frozenset({"--draft", "-d"})
GH_VALUE_FLAGS = frozenset(
    {
        "-R",
        "--repo",
        "-t",
        "--title",
        "-b",
        "--body",
        "-F",
        "--body-file",
        "-B",
        "--base",
        "-H",
        "--head",
        "-a",
        "--assignee",
        "-l",
        "--label",
        "-m",
        "--milestone",
        "-p",
        "--project",
        "-r",
        "--reviewer",
        "-T",
        "--template",
        "--recover",
    }
)
ENV_ASSIGNMENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=.*")
PR_NUMBER_RE = re.compile(r"^#?\d+$")
PR_OPERANDS_MIN = 2
RUN_FIELDS = "databaseId,workflowName,status,conclusion"

CommandRunner = Callable[[Sequence[str], Path, float], tuple[int, str]]


def default_run(argv: Sequence[str], cwd: Path, timeout: float) -> tuple[int, str]:
    try:
        completed = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
            list(argv),
            cwd=cwd,
            capture_output=True,
            text=True,
            check=False,
            timeout=timeout,
        )
    except (OSError, subprocess.SubprocessError):
        return 127, ""
    return completed.returncode, completed.stdout or ""


@dataclass(frozen=True, slots=True)
class Env:
    run: CommandRunner = default_run
    clock: Callable[[], float] = time.time
    plugin_root: Path = PLUGIN_ROOT


@dataclass(frozen=True, slots=True)
class Trigger:
    kind: str
    target: Path
    repo: str = ""
    branch: str = ""
    source_ref: str = ""
    pr_ref: str = ""


@dataclass(frozen=True, slots=True)
class WatchEntry:
    branch: str
    sha: str
    repo: str
    root: str
    created_at: float
    in_progress_prompts: int = 0
    failed_prompted_sha: str = ""


@dataclass(frozen=True, slots=True)
class CiRun:
    run_id: int
    workflow: str
    status: str
    conclusion: str


def _is_antigravity(payload: Mapping[str, object]) -> bool:
    return "hookEventName" in payload or "toolCall" in payload


def _event_name(payload: Mapping[str, object]) -> str:
    raw = payload.get("hook_event_name", payload.get("hookEventName"))
    return raw if isinstance(raw, str) else ""


def _claude_tool_ok(response: object) -> bool:
    if not isinstance(response, dict):
        return True
    if response.get("is_error") is True or response.get("interrupted") is True:
        return False
    code = response.get("exitCode")
    return not (isinstance(code, int) and not isinstance(code, bool) and code != 0)


def _antigravity_command(payload: Mapping[str, object], cwd: Path) -> tuple[str, Path] | None:
    tool_call = payload.get("toolCall")
    if not isinstance(tool_call, dict) or payload.get("error"):
        return None
    name = tool_call.get("name")
    args = tool_call.get("args")
    if name not in SHELL_TOOLS or not isinstance(args, dict):
        return None
    cmd = args.get("CommandLine")
    if not isinstance(cmd, str) or not cmd:
        return None
    raw_cwd = args.get("Cwd")
    if isinstance(raw_cwd, str) and raw_cwd:
        candidate = (cwd / raw_cwd).resolve()
        if candidate.is_dir():
            return cmd, candidate
    return cmd, cwd


def _command_from_payload(payload: Mapping[str, object], cwd: Path) -> tuple[str, Path] | None:
    if "toolCall" in payload:
        return _antigravity_command(payload, cwd)
    if payload.get("tool_name") not in SHELL_TOOLS or not _claude_tool_ok(
        payload.get("tool_response")
    ):
        return None
    tool_input = payload.get("tool_input")
    if not isinstance(tool_input, dict):
        return None
    cmd = tool_input.get("command")
    return (cmd, cwd) if isinstance(cmd, str) and cmd else None


def _base_name(word: str) -> str:
    return PurePosixPath(word).name


def _skip_wrapper_args(words: Sequence[str], index: int, wrapper: str) -> int:
    while index < len(words) and (
        words[index].startswith("-") or ENV_ASSIGNMENT.match(words[index])
    ):
        flag = words[index]
        index += 1
        if flag == "--":
            break
        if flag in WRAPPER_VALUE_FLAGS and index < len(words):
            index += 1
    if wrapper == "timeout" and index < len(words):
        index += 1
    return index


def _strip_prefixes(words: Sequence[str]) -> list[str]:
    index = 0
    while index < len(words):
        word = words[index]
        if ENV_ASSIGNMENT.match(word):
            index += 1
            continue
        name = _base_name(word)
        if name in WRAPPERS:
            index = _skip_wrapper_args(words, index + 1, name)
            continue
        break
    return list(words[index:])


def _cd_target(words: Sequence[str], current: Path) -> Path:
    dest: str | None = None
    after_double_dash = False
    for word in words[1:]:
        if not after_double_dash and word == "--":
            after_double_dash = True
            continue
        if not after_double_dash and word.startswith("-"):
            continue
        dest = word
        break
    if not dest or dest == "-" or "$" in dest:
        return current
    candidate = (current / dest).resolve()
    return candidate if candidate.is_dir() else current


def _gh_pr_trigger(
    operands: Sequence[str],
    target: Path,
    *,
    repo: str,
    branch: str,
    flags: set[str],
) -> Trigger | None:
    sub = tuple(operands[:PR_OPERANDS_MIN])
    if sub == ("pr", "create"):
        if flags & GH_DRAFT_FLAGS:
            return None
        return Trigger(kind="pr_create", target=target, repo=repo, branch=branch)
    if sub == ("pr", "ready") and "--undo" not in flags:
        if len(operands) > PR_OPERANDS_MIN:
            selector = operands[PR_OPERANDS_MIN]
            if PR_NUMBER_RE.fullmatch(selector) or "://" in selector:
                return Trigger(kind="pr_ready", target=target, repo=repo, pr_ref=selector)
            return Trigger(kind="pr_ready", target=target, repo=repo, branch=selector)
        return Trigger(kind="pr_ready", target=target, repo=repo, branch=branch)
    return None


def _gh_pr_command(words: Sequence[str], target: Path) -> Trigger | None:
    operands: list[str] = []
    flags: set[str] = set()
    repo = ""
    branch = ""
    index = 1
    while index < len(words):
        word = words[index]
        index += 1
        if word in GH_VALUE_FLAGS:
            value = words[index] if index < len(words) else ""
            index += 1
            if word in {"-R", "--repo"}:
                repo = value
            elif word in {"-H", "--head"}:
                branch = value
            continue
        if word.startswith("--repo="):
            repo = word.split("=", 1)[1]
        elif word.startswith("--head="):
            branch = word.split("=", 1)[1]
        elif word.startswith("-"):
            flags.add(word)
        else:
            operands.append(word)
    return _gh_pr_trigger(operands, target, repo=repo, branch=branch, flags=flags)


def _parse_push_refspec(spec: str) -> tuple[str, str] | None:
    cleaned = spec.lstrip("+")
    if not cleaned or cleaned.startswith(":"):
        return None
    if ":" in cleaned:
        src, dst = cleaned.split(":", 1)
        if not dst or src.startswith("refs/tags/") or dst.startswith("refs/tags/"):
            return None
        return dst.removeprefix("refs/heads/"), src
    if cleaned.startswith("refs/tags/"):
        return None
    if cleaned == "HEAD":
        return "", "HEAD"
    return cleaned.removeprefix("refs/heads/"), cleaned


def _parse_git_push_args(rest: Sequence[str], target: Path) -> Trigger | None:
    positionals: list[str] = []
    has_tags = False
    after_double_dash = False
    index = 0
    while index < len(rest):
        word = rest[index]
        index += 1
        if not after_double_dash and word == "--":
            after_double_dash = True
            continue
        if not after_double_dash and word.startswith("-"):
            if word in GIT_PUSH_SKIP_FLAGS:
                return None
            if word == "--tags":
                has_tags = True
            elif word in GIT_PUSH_VALUE_FLAGS:
                index += 1
            continue
        positionals.append(word)
    refspecs = positionals[1:]
    if not refspecs:
        return None if has_tags else Trigger(kind="git_push", target=target)
    branch_specs = [
        parsed for spec in refspecs if (parsed := _parse_push_refspec(spec)) is not None
    ]
    if not branch_specs:
        return None
    branch, source_ref = branch_specs[-1]
    return Trigger(kind="git_push", target=target, branch=branch, source_ref=source_ref)


def _git_push(words: Sequence[str], current: Path) -> Trigger | None:
    target = current
    index = 1
    while index < len(words):
        word = words[index]
        index += 1
        if word in GIT_GLOBAL_VALUE_FLAGS:
            value = words[index] if index < len(words) else ""
            index += 1
            if word == "-C" and value and "$" not in value:
                candidate = (current / value).resolve()
                if candidate.is_dir():
                    target = candidate
            continue
        if word.startswith("-"):
            continue
        if word != "push":
            return None
        return _parse_git_push_args(words[index:], target)
    return None


def detect_trigger(command: str, cwd: Path) -> Trigger | None:
    parsed = shell.parse(command)
    current = cwd
    found: Trigger | None = None
    for simple in parsed.commands:
        words = _strip_prefixes(simple.words)
        if not words:
            continue
        name = _base_name(words[0])
        if name == "cd":
            current = _cd_target(words, current)
        elif name == "gh":
            found = _gh_pr_command(words, current) or found
        elif name == "git":
            found = _git_push(words, current) or found
    return found


def _run_budgeted(
    argv: Sequence[str],
    cwd: Path,
    cap: float,
    *,
    env: Env,
    deadline: float | None = None,
) -> tuple[int, str]:
    if deadline is None:
        return env.run(argv, cwd, cap)
    remaining = deadline - env.clock()
    if remaining <= 0:
        return 127, ""
    return env.run(argv, cwd, min(cap, remaining))


def _git_output(
    root: Path,
    args: Sequence[str],
    *,
    env: Env,
    deadline: float | None = None,
) -> str | None:
    code, out = _run_budgeted(
        ["git", "-C", str(root), *args],
        root,
        GIT_TIMEOUT_SECONDS,
        env=env,
        deadline=deadline,
    )
    value = out.strip()
    return value if code == 0 and value else None


def _common_dir(root: Path, *, env: Env, deadline: float | None = None) -> Path | None:
    raw = _git_output(
        root,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        env=env,
        deadline=deadline,
    )
    return Path(raw) if raw else None


def _session_id(payload: Mapping[str, object]) -> str:
    raw = payload.get("session_id", payload.get("conversationId"))
    return raw if isinstance(raw, str) and raw else ""


@contextlib.contextmanager
def _watch_lock(state_path: Path) -> Generator[None]:
    lock_path = state_path.with_name(f"{state_path.name}{LOCK_SUFFIX}")
    try:
        descriptor = os.open(lock_path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    except OSError:
        yield
        return
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        yield
    finally:
        os.close(descriptor)


def load_watches(path: Path, now: float) -> dict[str, WatchEntry]:
    try:
        raw: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    table = raw.get("watches") if isinstance(raw, dict) else None
    if not isinstance(table, dict):
        return {}
    entries: dict[str, WatchEntry] = {}
    for key, item in table.items():
        if not isinstance(key, str) or not isinstance(item, dict):
            continue
        entry = _parse_entry(item)
        if entry is not None and now - entry.created_at <= TTL_SECONDS:
            entries[key] = entry
    return entries


def _parse_entry(item: Mapping[str, object]) -> WatchEntry | None:
    branch = item.get("branch")
    sha = item.get("sha")
    repo = item.get("repo", "")
    root = item.get("root", "")
    created_at = item.get("created_at")
    prompts = item.get("in_progress_prompts", 0)
    failed_sha = item.get("failed_prompted_sha", "")
    if not (
        isinstance(branch, str)
        and branch
        and isinstance(sha, str)
        and sha
        and isinstance(repo, str)
        and isinstance(root, str)
        and isinstance(created_at, (int, float))
        and not isinstance(created_at, bool)
        and isinstance(prompts, int)
        and not isinstance(prompts, bool)
        and isinstance(failed_sha, str)
    ):
        return None
    return WatchEntry(
        branch=branch,
        sha=sha,
        repo=repo,
        root=root,
        created_at=float(created_at),
        in_progress_prompts=prompts,
        failed_prompted_sha=failed_sha,
    )


def save_watches(path: Path, watches: Mapping[str, WatchEntry]) -> None:
    payload = {"watches": {key: asdict(entry) for key, entry in watches.items()}}
    try:
        events.replace(path, json.dumps(payload, sort_keys=True) + "\n")
    except OSError:
        return


def has_open_non_draft_pr(
    root: Path,
    branch: str,
    *,
    repo: str,
    env: Env,
    deadline: float | None = None,
) -> bool:
    argv = ["gh", "pr", "list"]
    if repo:
        argv.extend(["-R", repo])
    argv.extend(["--head", branch, "--state", "open", "--json", "number,isDraft"])
    code, out = _run_budgeted(argv, root, GH_TIMEOUT_SECONDS, env=env, deadline=deadline)
    if code != 0:
        return False
    try:
        parsed: object = json.loads(out)
    except ValueError:
        return False
    if not isinstance(parsed, list):
        return False
    return any(isinstance(item, dict) and item.get("isDraft") is not True for item in parsed)


def _pr_view_head(
    root: Path,
    pr_ref: str,
    *,
    repo: str,
    env: Env,
    deadline: float | None = None,
) -> tuple[str, str]:
    argv = ["gh", "pr", "view", pr_ref]
    if repo:
        argv.extend(["-R", repo])
    argv.extend(["--json", "headRefName,headRefOid"])
    code, out = _run_budgeted(argv, root, GH_TIMEOUT_SECONDS, env=env, deadline=deadline)
    if code != 0:
        return "", ""
    try:
        parsed: object = json.loads(out)
    except ValueError:
        return "", ""
    if not isinstance(parsed, dict):
        return "", ""
    branch = parsed.get("headRefName")
    sha = parsed.get("headRefOid")
    return (
        branch if isinstance(branch, str) else "",
        sha if isinstance(sha, str) else "",
    )


def _list_runs(
    entry: WatchEntry,
    fallback_cwd: Path,
    *,
    env: Env,
    deadline: float | None = None,
) -> list[CiRun] | None:
    target = Path(entry.root) if entry.root and Path(entry.root).is_dir() else fallback_cwd
    argv = ["gh", "run", "list"]
    if entry.repo:
        argv.extend(["-R", entry.repo])
    argv.extend(["--branch", entry.branch, "--commit", entry.sha, "--json", RUN_FIELDS])
    code, out = _run_budgeted(argv, target, GH_TIMEOUT_SECONDS, env=env, deadline=deadline)
    if code != 0:
        return None
    try:
        parsed: object = json.loads(out)
    except ValueError:
        return None
    if not isinstance(parsed, list):
        return None
    runs: list[CiRun] = []
    for item in parsed:
        if not isinstance(item, dict):
            continue
        rid = item.get("databaseId")
        if not isinstance(rid, int) or isinstance(rid, bool):
            continue
        wf = item.get("workflowName")
        status = item.get("status")
        conclusion = item.get("conclusion")
        runs.append(
            CiRun(
                run_id=rid,
                workflow=wf if isinstance(wf, str) and wf else "workflow",
                status=status if isinstance(status, str) else "",
                conclusion=conclusion if isinstance(conclusion, str) else "",
            )
        )
    return runs


def _watch_command(entry: WatchEntry, plugin_root: Path) -> str:
    script = plugin_root / "scripts/watch_ci.py"
    parts = [
        f"python3 -E -s {shlex.quote(str(script))}",
        f"--branch {shlex.quote(entry.branch)}",
        f"--sha {shlex.quote(entry.sha)}",
    ]
    if entry.root:
        parts.append(f"--cwd {shlex.quote(entry.root)}")
    if entry.repo:
        parts.append(f"--repo {shlex.quote(entry.repo)}")
    return " ".join(parts)


def _allow_response(*, antigravity: bool) -> str:
    return "{}" if antigravity else ""


def _block_response(reason: str, *, antigravity: bool) -> str:
    decision = "continue" if antigravity else "block"
    return json.dumps({"decision": decision, "reason": reason})


def _resolve_sha(
    root: Path,
    explicit_ref: str,
    *,
    env: Env,
    deadline: float | None = None,
) -> str:
    if explicit_ref:
        ref = explicit_ref.split(":", 1)[-1]
        for candidate in (f"{ref}^{{commit}}", f"refs/remotes/origin/{ref}^{{commit}}"):
            resolved = _git_output(
                root, ["rev-parse", "--verify", candidate], env=env, deadline=deadline
            )
            if resolved:
                return resolved
    return _git_output(root, ["rev-parse", "HEAD"], env=env, deadline=deadline) or ""


def _resolve_trigger_target(
    trigger: Trigger,
    target_root: Path,
    *,
    env: Env,
    deadline: float,
) -> tuple[str, str]:
    branch = trigger.branch
    sha = ""
    if trigger.pr_ref:
        branch, sha = _pr_view_head(
            target_root, trigger.pr_ref, repo=trigger.repo, env=env, deadline=deadline
        )
    if not branch:
        branch = (
            _git_output(
                target_root, ["rev-parse", "--abbrev-ref", "HEAD"], env=env, deadline=deadline
            )
            or ""
        )
    if not sha:
        sha = _resolve_sha(
            target_root, trigger.source_ref or trigger.branch, env=env, deadline=deadline
        )
    return branch, sha


def _record_watch(
    trigger: Trigger,
    payload: Mapping[str, object],
    *,
    cwd: Path,
    env: Env,
) -> None:
    target_root = repository_root(trigger.target)
    if (target_root / IGNORE_FILE).is_file():
        return
    now = env.clock()
    deadline = now + POST_TOOL_BUDGET_SECONDS
    branch, sha = _resolve_trigger_target(trigger, target_root, env=env, deadline=deadline)
    if not branch or branch == "HEAD" or branch in MAIN_BRANCHES or not sha:
        return
    state_dir = _common_dir(cwd, env=env, deadline=deadline) or _common_dir(
        target_root, env=env, deadline=deadline
    )
    if state_dir is None:
        return
    state_path = state_dir / STATE_NAME
    key = _session_id(payload) or f"branch:{branch}"
    existing = load_watches(state_path, now).get(key)
    if (
        trigger.kind == "git_push"
        and (existing is None or existing.branch != branch)
        and not has_open_non_draft_pr(
            target_root, branch, repo=trigger.repo, env=env, deadline=deadline
        )
    ):
        return
    with _watch_lock(state_path):
        watches = load_watches(state_path, now)
        locked_existing = watches.get(key)
        same_branch_repo = (
            locked_existing.repo
            if locked_existing is not None and locked_existing.branch == branch
            else ""
        )
        repo = trigger.repo or same_branch_repo
        watches[key] = WatchEntry(
            branch=branch,
            sha=sha,
            repo=repo,
            root=str(target_root),
            created_at=now,
        )
        save_watches(state_path, watches)


def handle_post_tool(payload: Mapping[str, object], cwd: Path, env: Env) -> str:
    antigravity = _is_antigravity(payload)
    extracted = _command_from_payload(payload, cwd)
    if extracted is not None:
        command, command_cwd = extracted
        trigger = detect_trigger(command, command_cwd)
        if trigger is not None:
            _record_watch(trigger, payload, cwd=cwd, env=env)
    return _allow_response(antigravity=antigravity)


def _stop_key(
    payload: Mapping[str, object],
    repo_dir: Path,
    *,
    env: Env,
    deadline: float,
) -> str:
    sid = _session_id(payload)
    if sid:
        return sid
    branch = (
        _git_output(repo_dir, ["rev-parse", "--abbrev-ref", "HEAD"], env=env, deadline=deadline)
        or ""
    )
    return f"branch:{branch}" if branch and branch != "HEAD" else ""


def _repo_common_dir(path: Path, *, env: Env, deadline: float) -> Path | None:
    dot_git = path / ".git"
    if dot_git.is_dir():
        return dot_git
    return _common_dir(path, env=env, deadline=deadline)


def _stop_state_dirs(
    payload: Mapping[str, object],
    cwd: Path,
    *,
    env: Env,
    deadline: float,
) -> list[tuple[Path, Path]]:
    primary = _common_dir(cwd, env=env, deadline=deadline)
    if primary is not None:
        return [(primary, cwd)]
    roots: list[Path] = []
    raw_roots = payload.get("workspaceRoots")
    if isinstance(raw_roots, list):
        roots.extend(Path(item) for item in raw_roots if isinstance(item, str) and item)
    elif cwd.is_dir():
        roots.extend(
            child for child in sorted(cwd.iterdir()) if child.is_dir() and (child / ".git").exists()
        )
    found: list[tuple[Path, Path]] = []
    seen: set[Path] = set()
    for candidate in roots:
        common = _repo_common_dir(candidate, env=env, deadline=deadline)
        if common is not None and common not in seen and (common / STATE_NAME).is_file():
            seen.add(common)
            found.append((common, candidate))
    return found


def _evaluate_stop(
    entry: WatchEntry,
    runs: list[CiRun],
    *,
    now: float,
    plugin_root: Path,
) -> tuple[WatchEntry | None, str | None]:
    cmd = _watch_command(entry, plugin_root)
    pending = [run for run in runs if run.status != "completed"]
    failed = [
        run
        for run in runs
        if run.status == "completed" and run.conclusion not in PASSING_CONCLUSIONS
    ]
    if not runs:
        if (
            now - entry.created_at <= REGISTER_GRACE_SECONDS
            and entry.in_progress_prompts < MAX_IN_PROGRESS_PROMPTS
        ):
            updated = WatchEntry(
                branch=entry.branch,
                sha=entry.sha,
                repo=entry.repo,
                root=entry.root,
                created_at=entry.created_at,
                in_progress_prompts=entry.in_progress_prompts + 1,
                failed_prompted_sha=entry.failed_prompted_sha,
            )
            reason = (
                f"Ratchet CI watch: PR on {entry.branch}@{entry.sha[:8]} was just pushed and "
                f"CI runs are still registering. Watch CI to completion before stopping: {cmd}"
            )
            return updated, reason
        return None, None
    if pending:
        if entry.in_progress_prompts < MAX_IN_PROGRESS_PROMPTS:
            updated = WatchEntry(
                branch=entry.branch,
                sha=entry.sha,
                repo=entry.repo,
                root=entry.root,
                created_at=entry.created_at,
                in_progress_prompts=entry.in_progress_prompts + 1,
                failed_prompted_sha=entry.failed_prompted_sha,
            )
            summary = ", ".join(f"#{run.run_id} ({run.workflow}: {run.status})" for run in pending)
            reason = (
                f"Ratchet CI watch: CI for {entry.branch}@{entry.sha[:8]} is still running "
                f"({summary}). Watch it to completion before stopping: {cmd}"
            )
            return updated, reason
        return None, None
    if failed and entry.failed_prompted_sha != entry.sha:
        updated = WatchEntry(
            branch=entry.branch,
            sha=entry.sha,
            repo=entry.repo,
            root=entry.root,
            created_at=entry.created_at,
            in_progress_prompts=entry.in_progress_prompts,
            failed_prompted_sha=entry.sha,
        )
        summary = ", ".join(
            f"#{run.run_id} ({run.workflow}: {run.conclusion or 'failed'})" for run in failed
        )
        first_id = failed[0].run_id
        repo_flag = f" -R {shlex.quote(entry.repo)}" if entry.repo else ""
        reason = (
            f"Ratchet CI watch: CI failed for {entry.branch}@{entry.sha[:8]} ({summary}). "
            f"Inspect `gh run view {first_id}{repo_flag} --log-failed` (or run `{cmd}`) and "
            "either fix and push or report the external blocker/dispute to the owner."
        )
        return updated, reason
    return None, None


def _skip_antigravity_stop(payload: Mapping[str, object]) -> bool:
    if payload.get("fullyIdle") is False:
        return True
    termination = payload.get("terminationReason")
    return isinstance(termination, str) and termination not in STOP_TERMINATION_OK


def _check_state_dir(
    state_dir: Path,
    repo_dir: Path,
    payload: Mapping[str, object],
    *,
    env: Env,
    deadline: float,
) -> str | None:
    now = env.clock()
    state_path = state_dir / STATE_NAME
    key = _stop_key(payload, repo_dir, env=env, deadline=deadline)
    entry = load_watches(state_path, now).get(key)
    if entry is None:
        return None
    runs = _list_runs(entry, repo_dir, env=env, deadline=deadline)
    if runs is None:
        return None
    with _watch_lock(state_path):
        watches = load_watches(state_path, now)
        current = watches.get(key)
        if current is None or current.sha != entry.sha or current.branch != entry.branch:
            return None
        updated, reason = _evaluate_stop(current, runs, now=now, plugin_root=env.plugin_root)
        if updated is None:
            watches.pop(key, None)
        else:
            watches[key] = updated
        save_watches(state_path, watches)
        return reason


def handle_stop(payload: Mapping[str, object], cwd: Path, env: Env) -> str:
    antigravity = _is_antigravity(payload)
    if antigravity and _skip_antigravity_stop(payload):
        return _allow_response(antigravity=True)
    deadline = env.clock() + STOP_BUDGET_SECONDS
    for state_dir, repo_dir in _stop_state_dirs(payload, cwd, env=env, deadline=deadline):
        reason = _check_state_dir(state_dir, repo_dir, payload, env=env, deadline=deadline)
        if reason is not None:
            return _block_response(reason, antigravity=antigravity)
    return _allow_response(antigravity=antigravity)


def main(root: Path, payload: Mapping[str, object], env: Env | None = None) -> int:
    active_env = env or Env()
    event = _event_name(payload)
    if event == "PostToolUse":
        out = handle_post_tool(payload, root, active_env)
    elif event == "Stop":
        out = handle_stop(payload, root, active_env)
    else:
        out = ""
    if out:
        sys.stdout.write(out + "\n")
    return 0
