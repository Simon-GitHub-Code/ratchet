from __future__ import annotations

import json
import re
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING

from ratchet_guards import events, shell
from ratchet_guards.hook import PLUGIN_ROOT, repository_root
from ratchet_guards.refs import MAIN_BRANCHES

if TYPE_CHECKING:
    from collections.abc import Mapping

STATE_NAME = "ratchet-ci-watch.json"
IGNORE_FILE = ".ratchet-ignore"
TTL_SECONDS = 7200.0
REGISTER_GRACE_SECONDS = 30.0
MAX_IN_PROGRESS_PROMPTS = 3
GH_TIMEOUT_SECONDS = 8.0
GIT_TIMEOUT_SECONDS = 5.0
PASSING_CONCLUSIONS = frozenset({"success", "skipped", "neutral"})
STOP_TERMINATION_OK = frozenset({"", "NO_TOOL_CALL"})
SHELL_TOOLS = frozenset({"Bash", "run_command", "run_terminal_command", "Shell"})
WRAPPERS = frozenset({"command", "env", "nohup", "nice", "time", "timeout", "stdbuf"})
WRAPPER_VALUE_FLAGS = frozenset({"-u", "-C", "--chdir", "-n", "-k", "-s", "-i", "-o", "-e"})
GIT_GLOBAL_VALUE_FLAGS = frozenset(
    {"-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"}
)
GIT_PUSH_SKIP_FLAGS = frozenset({"--delete", "-d", "--dry-run", "-n", "--tags"})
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


def _command_from_payload(payload: Mapping[str, object]) -> str | None:
    tool_call = payload.get("toolCall")
    if isinstance(tool_call, dict):
        if payload.get("error"):
            return None
        name = tool_call.get("name")
        args = tool_call.get("args")
        if name not in SHELL_TOOLS or not isinstance(args, dict):
            return None
        cmd = args.get("CommandLine")
        return cmd if isinstance(cmd, str) and cmd else None
    if payload.get("tool_name") not in SHELL_TOOLS or not _claude_tool_ok(
        payload.get("tool_response")
    ):
        return None
    tool_input = payload.get("tool_input")
    if not isinstance(tool_input, dict):
        return None
    cmd = tool_input.get("command")
    return cmd if isinstance(cmd, str) and cmd else None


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


def _gh_pr_create(words: Sequence[str], target: Path) -> Trigger | None:
    operands: list[str] = []
    repo = ""
    branch = ""
    index = 1
    while index < len(words):
        word = words[index]
        index += 1
        if word in GH_DRAFT_FLAGS:
            return None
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
            continue
        if word.startswith("--head="):
            branch = word.split("=", 1)[1]
            continue
        if not word.startswith("-"):
            operands.append(word)
    if tuple(operands[:2]) == ("pr", "create"):
        return Trigger(kind="pr_create", target=target, repo=repo, branch=branch)
    return None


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
        rest = words[index:]
        if any(flag in GIT_PUSH_SKIP_FLAGS for flag in rest):
            return None
        return Trigger(kind="git_push", target=target)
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
            found = _gh_pr_create(words, current) or found
        elif name == "git":
            found = _git_push(words, current) or found
    return found


def _git_output(root: Path, args: Sequence[str], env: Env) -> str | None:
    code, out = env.run(["git", "-C", str(root), *args], root, GIT_TIMEOUT_SECONDS)
    value = out.strip()
    return value if code == 0 and value else None


def _common_dir(root: Path, env: Env) -> Path | None:
    raw = _git_output(root, ["rev-parse", "--path-format=absolute", "--git-common-dir"], env)
    return Path(raw) if raw else None


def _session_id(payload: Mapping[str, object]) -> str:
    raw = payload.get("session_id", payload.get("conversationId"))
    return raw if isinstance(raw, str) and raw else ""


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


def has_open_non_draft_pr(root: Path, branch: str, *, repo: str, env: Env) -> bool:
    argv = ["gh", "pr", "list"]
    if repo:
        argv.extend(["-R", repo])
    argv.extend(["--head", branch, "--state", "open", "--json", "number,isDraft"])
    code, out = env.run(argv, root, GH_TIMEOUT_SECONDS)
    if code != 0:
        return False
    try:
        parsed: object = json.loads(out)
    except ValueError:
        return False
    if not isinstance(parsed, list):
        return False
    return any(isinstance(item, dict) and item.get("isDraft") is not True for item in parsed)


def _list_runs(entry: WatchEntry, fallback_cwd: Path, env: Env) -> list[CiRun] | None:
    target = Path(entry.root) if entry.root and Path(entry.root).is_dir() else fallback_cwd
    argv = ["gh", "run", "list"]
    if entry.repo:
        argv.extend(["-R", entry.repo])
    argv.extend(["--branch", entry.branch, "--commit", entry.sha, "--json", RUN_FIELDS])
    code, out = env.run(argv, target, GH_TIMEOUT_SECONDS)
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
    parts = [f'python3 -E -s "{script}"', f"--branch {entry.branch}", f"--sha {entry.sha}"]
    if entry.repo:
        parts.append(f"--repo {entry.repo}")
    return " ".join(parts)


def _allow_response(*, antigravity: bool) -> str:
    return "{}" if antigravity else ""


def _block_response(reason: str, *, antigravity: bool) -> str:
    decision = "continue" if antigravity else "block"
    return json.dumps({"decision": decision, "reason": reason})


def _resolve_sha(root: Path, explicit_branch: str, env: Env) -> str:
    if explicit_branch:
        ref = explicit_branch.split(":", 1)[-1]
        for candidate in (f"{ref}^{{commit}}", f"refs/remotes/origin/{ref}^{{commit}}"):
            resolved = _git_output(root, ["rev-parse", "--verify", candidate], env)
            if resolved:
                return resolved
    return _git_output(root, ["rev-parse", "HEAD"], env) or ""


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
    branch = trigger.branch or (
        _git_output(target_root, ["rev-parse", "--abbrev-ref", "HEAD"], env) or ""
    )
    sha = _resolve_sha(target_root, trigger.branch, env)
    if not branch or branch == "HEAD" or branch in MAIN_BRANCHES or not sha:
        return
    state_dir = _common_dir(cwd, env) or _common_dir(target_root, env)
    if state_dir is None:
        return
    now = env.clock()
    state_path = state_dir / STATE_NAME
    watches = load_watches(state_path, now)
    key = _session_id(payload) or f"branch:{branch}"
    existing = watches.get(key)
    if (
        trigger.kind == "git_push"
        and (existing is None or existing.branch != branch)
        and not has_open_non_draft_pr(target_root, branch, repo=trigger.repo, env=env)
    ):
        return
    same_branch_repo = existing.repo if existing is not None and existing.branch == branch else ""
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
    command = _command_from_payload(payload)
    if command is not None and (trigger := detect_trigger(command, cwd)) is not None:
        _record_watch(trigger, payload, cwd=cwd, env=env)
    return _allow_response(antigravity=antigravity)


def _stop_key(payload: Mapping[str, object], cwd: Path, env: Env) -> str:
    sid = _session_id(payload)
    if sid:
        return sid
    branch = _git_output(cwd, ["rev-parse", "--abbrev-ref", "HEAD"], env) or ""
    return f"branch:{branch}" if branch and branch != "HEAD" else ""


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
        repo_flag = f" -R {entry.repo}" if entry.repo else ""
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


def handle_stop(payload: Mapping[str, object], cwd: Path, env: Env) -> str:
    antigravity = _is_antigravity(payload)
    if antigravity and _skip_antigravity_stop(payload):
        return _allow_response(antigravity=True)
    state_dir = _common_dir(cwd, env)
    if state_dir is None:
        return _allow_response(antigravity=antigravity)
    now = env.clock()
    state_path = state_dir / STATE_NAME
    watches = load_watches(state_path, now)
    key = _stop_key(payload, cwd, env)
    entry = watches.get(key)
    if entry is None:
        return _allow_response(antigravity=antigravity)
    runs = _list_runs(entry, cwd, env)
    if runs is None:
        return _allow_response(antigravity=antigravity)
    updated, reason = _evaluate_stop(entry, runs, now=now, plugin_root=env.plugin_root)
    if updated is None:
        watches.pop(key, None)
    else:
        watches[key] = updated
    save_watches(state_path, watches)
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
