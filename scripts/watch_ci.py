#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Protocol

if TYPE_CHECKING:
    from collections.abc import Callable, Sequence

PASSING_CONCLUSIONS = frozenset({"success", "skipped", "neutral"})
MAX_PASSES = 3
DEFAULT_WAIT_SECONDS = 30.0
DEFAULT_POLL_SECONDS = 3.0
DEFAULT_LOG_LINES = 80
RUN_FIELDS = "databaseId,workflowName,status,conclusion,url"


@dataclass(frozen=True, slots=True)
class RunResult:
    returncode: int
    stdout: str
    stderr: str


class Runner(Protocol):
    def __call__(self, argv: Sequence[str], cwd: Path, *, capture: bool) -> RunResult: ...


def default_runner(argv: Sequence[str], cwd: Path, *, capture: bool) -> RunResult:
    try:
        completed = subprocess.run(
            list(argv),
            cwd=cwd,
            capture_output=capture,
            text=True,
            check=False,
        )
    except OSError as error:
        return RunResult(127, "", str(error))
    return RunResult(completed.returncode, completed.stdout or "", completed.stderr or "")


@dataclass(frozen=True, slots=True)
class WatchConfig:
    branch: str = ""
    sha: str = ""
    repo: str = ""
    cwd: Path | None = None
    wait: float = DEFAULT_WAIT_SECONDS
    poll: float = DEFAULT_POLL_SECONDS
    log_lines: int = DEFAULT_LOG_LINES


@dataclass(frozen=True, slots=True)
class WatchDeps:
    run: Runner = default_runner
    clock: Callable[[], float] = time.monotonic
    sleep: Callable[[float], None] = time.sleep


def _git_value(root: Path, *args: str, run: Runner) -> str | None:
    result = run(["git", *args], root, capture=True)
    value = result.stdout.strip()
    return value if result.returncode == 0 and value else None


def _repo_args(repo: str) -> list[str]:
    return ["-R", repo] if repo else []


def list_runs(
    branch: str,
    sha: str,
    *,
    repo: str = "",
    cwd: Path,
    run: Runner = default_runner,
) -> tuple[list[dict[str, object]], str | None]:
    argv = [
        "gh",
        "run",
        "list",
        *_repo_args(repo),
        "--branch",
        branch,
        "--commit",
        sha,
        "--json",
        RUN_FIELDS,
    ]
    result = run(argv, cwd, capture=True)
    if result.returncode != 0:
        detail = result.stderr.strip() or result.stdout.strip() or f"exit {result.returncode}"
        return [], f"gh run list failed: {detail}"
    try:
        parsed: object = json.loads(result.stdout)
    except ValueError as error:
        return [], f"gh run list returned unreadable JSON: {error}"
    if not isinstance(parsed, list):
        return [], "gh run list returned unexpected payload"
    return [item for item in parsed if isinstance(item, dict)], None


def _run_id(item: dict[str, object]) -> int | None:
    value = item.get("databaseId")
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _status(item: dict[str, object]) -> str:
    value = item.get("status")
    return value if isinstance(value, str) else ""


def _conclusion(item: dict[str, object]) -> str:
    value = item.get("conclusion")
    return value if isinstance(value, str) else ""


def _workflow(item: dict[str, object]) -> str:
    value = item.get("workflowName")
    return value if isinstance(value, str) and value else "workflow"


def _tail_failed_log(
    run_id: int,
    config: WatchConfig,
    *,
    root: Path,
    run: Runner,
) -> str:
    argv = ["gh", "run", "view", str(run_id), *_repo_args(config.repo), "--log-failed"]
    result = run(argv, root, capture=True)
    text = result.stdout if result.returncode == 0 else result.stderr or result.stdout
    lines = text.splitlines()
    return "\n".join(lines[-config.log_lines :]) if config.log_lines > 0 else ""


def _wait_for_runs(
    config: WatchConfig,
    root: Path,
    deps: WatchDeps,
) -> tuple[list[dict[str, object]], str | None]:
    deadline = deps.clock() + max(config.wait, 0.0)
    while True:
        runs, error = list_runs(config.branch, config.sha, repo=config.repo, cwd=root, run=deps.run)
        if error is not None or runs:
            return runs, error
        remaining = deadline - deps.clock()
        if remaining <= 0:
            return [], None
        deps.sleep(min(max(config.poll, 0.0), remaining))


def _watch_active(
    runs: list[dict[str, object]],
    config: WatchConfig,
    *,
    root: Path,
    run: Runner,
) -> tuple[list[dict[str, object]], str | None]:
    current = runs
    for _ in range(MAX_PASSES):
        pending = [
            rid
            for item in current
            if _status(item) != "completed" and (rid := _run_id(item)) is not None
        ]
        if not pending:
            return current, None
        for rid in pending:
            run(["gh", "run", "watch", str(rid), *_repo_args(config.repo)], root, capture=False)
        current, error = list_runs(config.branch, config.sha, repo=config.repo, cwd=root, run=run)
        if error is not None:
            return [], error
    return current, None


def _resolve_target(config: WatchConfig, root: Path, run: Runner) -> WatchConfig | None:
    branch = config.branch or (_git_value(root, "rev-parse", "--abbrev-ref", "HEAD", run=run) or "")
    if not branch or branch == "HEAD":
        print("watch-ci: pass --branch when HEAD is detached", file=sys.stderr)
        return None
    sha = config.sha or (_git_value(root, "rev-parse", "HEAD", run=run) or "")
    if not sha:
        print("watch-ci: could not resolve commit SHA", file=sys.stderr)
        return None
    return WatchConfig(
        branch=branch,
        sha=sha,
        repo=config.repo,
        cwd=root,
        wait=config.wait,
        poll=config.poll,
        log_lines=config.log_lines,
    )


def _report_runs(
    runs: list[dict[str, object]],
    config: WatchConfig,
    *,
    root: Path,
    run: Runner,
) -> int:
    failed: list[dict[str, object]] = []
    for item in runs:
        rid = _run_id(item)
        state = _conclusion(item) or _status(item) or "unknown"
        print(f"watch-ci: {_workflow(item)} (#{rid}): {state}")
        if _status(item) != "completed" or _conclusion(item) not in PASSING_CONCLUSIONS:
            failed.append(item)
    if not failed:
        return 0
    for item in failed:
        rid = _run_id(item)
        if rid is not None and _status(item) == "completed":
            tail = _tail_failed_log(rid, config, root=root, run=run)
            if tail:
                print(f"--- failed log for #{rid} ({_workflow(item)}) ---")
                print(tail)
    return 1


def watch_ci(
    config: WatchConfig | None = None,
    deps: WatchDeps | None = None,
) -> int:
    cfg = config or WatchConfig()
    dep = deps or WatchDeps()
    root = (cfg.cwd or Path.cwd()).resolve()
    target = _resolve_target(cfg, root, dep.run)
    if target is None:
        return 2
    runs, error = _wait_for_runs(target, root, dep)
    if error is not None:
        print(f"watch-ci: {error}", file=sys.stderr)
        return 2
    if not runs:
        print(
            f"watch-ci: no workflow runs registered for {target.branch}@{target.sha[:8]}"
            f" within {target.wait:g}s"
        )
        return 0
    runs, error = _watch_active(runs, target, root=root, run=dep.run)
    if error is not None:
        print(f"watch-ci: {error}", file=sys.stderr)
        return 2
    return _report_runs(runs, target, root=root, run=dep.run)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="watch_ci.py")
    parser.add_argument("--branch", default="")
    parser.add_argument("--sha", default="")
    parser.add_argument("--repo", default="")
    parser.add_argument("--cwd", type=Path, default=None)
    parser.add_argument("--wait", type=float, default=DEFAULT_WAIT_SECONDS)
    parser.add_argument("--poll", type=float, default=DEFAULT_POLL_SECONDS)
    parser.add_argument("--log-lines", type=int, default=DEFAULT_LOG_LINES)
    args = parser.parse_args(list(argv) if argv is not None else None)
    return watch_ci(
        WatchConfig(
            branch=args.branch,
            sha=args.sha,
            repo=args.repo,
            cwd=args.cwd,
            wait=args.wait,
            poll=args.poll,
            log_lines=args.log_lines,
        )
    )


if __name__ == "__main__":
    raise SystemExit(main())
