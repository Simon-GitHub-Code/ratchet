#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import re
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
JOB_LOG_PARTS = 3
ERROR_CONTEXT = re.compile(
    r"(?i)\b(panic|fatal|error|failed|exception|traceback|assertionerror)\b|::error::|^E\s{2,}|^FAIL\b"
)
TRANSIENT_FAILURE = re.compile(
    r"(?i)\b(?:etimedout|econnreset|econnrefused|eai_again|epipe|502|503|504|"
    r"rate[\s-]?limit|timed?\s*out|flak(?:y|e)|transient|connection\s+reset|"
    r"runner\s+lost\s+communication|operation\s+was\s+canceled|"
    r"could\s+not\s+resolve\s+host|no\s+workflow\s+runs\s+registered|"
    r"index\.lock|cannot\s+lock\s+ref|non-fast-forward|failed\s+to\s+push\s+some\s+refs)\b"
)


def is_transient_failure(text: str) -> bool:
    return bool(TRANSIENT_FAILURE.search(text))


def parse_failure_cards(output: str) -> list[dict[str, str]]:
    text = output.strip()
    if not text:
        return []
    cards: list[tuple[str, str, list[str]]] = []
    job = ""
    step = "unknown"
    excerpt: list[str] = []
    active = False
    for line in text.splitlines():
        if line.startswith("Job: "):
            if active:
                cards.append((job, step, excerpt))
            job, step, excerpt, active = line[5:].strip(), "unknown", [], True
        elif active and line.startswith("Step: "):
            step = line[6:].strip()
        elif active and not line.startswith("--- failed "):
            excerpt.append(line)
    if active:
        cards.append((job, step, excerpt))
    if not cards:
        return [{"job": "ci", "step": "unknown", "excerpt": text}]
    return [{"job": j, "step": s, "excerpt": "\n".join(lines).strip()} for j, s, lines in cards]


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
    register_wait: float = DEFAULT_WAIT_SECONDS
    poll: float = DEFAULT_POLL_SECONDS
    log_lines: int = DEFAULT_LOG_LINES


@dataclass(frozen=True, slots=True)
class WatchDeps:
    run: Runner = default_runner
    clock: Callable[[], float] = time.monotonic
    sleep: Callable[[float], None] = time.sleep


@dataclass(frozen=True, slots=True)
class FailedJob:
    name: str
    step: str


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


def _failed_step(steps: object) -> str:
    if not isinstance(steps, list):
        return "unknown"
    for step in steps:
        if not isinstance(step, dict):
            continue
        status = _status(step)
        conclusion = _conclusion(step)
        if status != "completed" or (conclusion and conclusion not in PASSING_CONCLUSIONS):
            name = step.get("name")
            return name if isinstance(name, str) and name else "unknown"
    return "unknown"


def _fetch_failed_jobs(
    run_id: int,
    config: WatchConfig,
    *,
    root: Path,
    run: Runner,
) -> list[FailedJob] | None:
    argv = ["gh", "run", "view", str(run_id), *_repo_args(config.repo), "--json", "jobs"]
    result = run(argv, root, capture=True)
    if result.returncode != 0:
        return None
    try:
        parsed: object = json.loads(result.stdout)
    except ValueError:
        return None
    raw_jobs = parsed.get("jobs") if isinstance(parsed, dict) else None
    if not isinstance(raw_jobs, list):
        return None
    failed: list[FailedJob] = []
    for job in raw_jobs:
        if not isinstance(job, dict):
            continue
        if _status(job) != "completed" or _conclusion(job) not in PASSING_CONCLUSIONS:
            raw_name = job.get("name")
            name = raw_name if isinstance(raw_name, str) and raw_name else "job"
            failed.append(FailedJob(name=name, step=_failed_step(job.get("steps"))))
    return failed or None


def _fetch_failed_log(
    run_id: int,
    config: WatchConfig,
    *,
    root: Path,
    run: Runner,
) -> str:
    argv = ["gh", "run", "view", str(run_id), *_repo_args(config.repo), "--log-failed"]
    result = run(argv, root, capture=True)
    return result.stdout if result.returncode == 0 else result.stderr or result.stdout


def _select_excerpt(lines: Sequence[str], limit: int) -> list[str]:
    if limit <= 0 or not lines:
        return []
    if len(lines) <= limit:
        return list(lines)
    head_budget = limit // 2
    tail_min = limit - head_budget
    hits = [i for i in range(len(lines) - tail_min) if ERROR_CONTEXT.search(lines[i])]
    chosen = set(hits[:head_budget])
    remaining = [idx for idx in range(len(lines)) if idx not in chosen]
    tail = remaining[-(limit - len(chosen)) :]
    return [lines[idx] for idx in sorted([*chosen, *tail])]


def _group_job_logs(text: str, job_names: set[str]) -> tuple[dict[str, list[str]], list[str]]:
    by_job: dict[str, list[str]] = {name: [] for name in job_names}
    unmatched: list[str] = []
    for line in text.splitlines():
        parts = line.split("\t", 2)
        if len(parts) == JOB_LOG_PARTS and parts[0] in by_job:
            by_job[parts[0]].append(parts[2])
        else:
            unmatched.append(line)
    return by_job, unmatched


def _print_failure_details(
    run_id: int,
    workflow: str,
    config: WatchConfig,
    *,
    root: Path,
    run: Runner,
) -> None:
    jobs = _fetch_failed_jobs(run_id, config, root=root, run=run)
    raw_log = _fetch_failed_log(run_id, config, root=root, run=run) if config.log_lines > 0 else ""
    if jobs is None:
        excerpt = _select_excerpt(raw_log.splitlines(), config.log_lines)
        if excerpt:
            print(f"--- failed log for #{run_id} ({workflow}) ---")
            print("\n".join(excerpt))
        return
    by_job, unmatched = _group_job_logs(raw_log, {job.name for job in jobs})
    matched_any = any(by_job.values())
    print(f"--- failed jobs for #{run_id} ({workflow}) ---")
    for job in jobs:
        print(f"Job: {job.name}")
        print(f"Step: {job.step}")
        lines = by_job[job.name] or (unmatched if len(jobs) == 1 else [])
        excerpt = _select_excerpt(lines, config.log_lines)
        if excerpt:
            print("\n".join(excerpt))
    if not matched_any and len(jobs) > 1 and unmatched:
        print("\n".join(_select_excerpt(unmatched, config.log_lines)))


def _wait_for_runs(
    config: WatchConfig,
    root: Path,
    deps: WatchDeps,
) -> tuple[list[dict[str, object]], str | None]:
    deadline = deps.clock() + max(config.register_wait, 0.0)
    while True:
        runs, error = list_runs(config.branch, config.sha, repo=config.repo, cwd=root, run=deps.run)
        if error is not None or runs:
            return runs, error
        remaining = deadline - deps.clock()
        if remaining <= 0:
            return [], None
        deps.sleep(min(max(config.poll, 0.0), remaining))


def _merge_runs(
    previous: list[dict[str, object]],
    latest: list[dict[str, object]],
) -> list[dict[str, object]]:
    if not latest:
        return previous
    merged: dict[int, dict[str, object]] = {}
    for item in previous:
        rid = _run_id(item)
        if rid is not None:
            merged[rid] = item
    extras: list[dict[str, object]] = []
    for item in latest:
        rid = _run_id(item)
        if rid is not None:
            merged[rid] = item
        else:
            extras.append(item)
    return [*merged.values(), *extras]


def _watch_active(
    runs: list[dict[str, object]],
    config: WatchConfig,
    *,
    root: Path,
    deps: WatchDeps,
) -> tuple[list[dict[str, object]], str | None]:
    current = runs
    for attempt in range(MAX_PASSES):
        pending = [
            rid
            for item in current
            if _status(item) != "completed" and (rid := _run_id(item)) is not None
        ]
        if not pending:
            return current, None
        for rid in pending:
            deps.run(
                ["gh", "run", "watch", str(rid), *_repo_args(config.repo)],
                root,
                capture=False,
            )
        latest, error = list_runs(
            config.branch, config.sha, repo=config.repo, cwd=root, run=deps.run
        )
        if error is not None:
            return [], error
        current = _merge_runs(current, latest)
        if (
            attempt + 1 < MAX_PASSES
            and any(_status(item) != "completed" for item in current)
            and config.poll > 0
        ):
            deps.sleep(config.poll)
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
        register_wait=config.register_wait,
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
            _print_failure_details(rid, _workflow(item), config, root=root, run=run)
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
            f" within {target.register_wait:g}s"
        )
        return 1
    runs, error = _watch_active(runs, target, root=root, deps=dep)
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
    parser.add_argument(
        "--register-wait",
        "--wait",
        dest="register_wait",
        type=float,
        default=DEFAULT_WAIT_SECONDS,
        help=(
            "Seconds to wait for workflow runs to register after push "
            "(does not cap total CI watch duration; --wait is a legacy alias)."
        ),
    )
    parser.add_argument("--poll", type=float, default=DEFAULT_POLL_SECONDS)
    parser.add_argument(
        "--log-lines",
        type=int,
        default=DEFAULT_LOG_LINES,
        help="Maximum excerpt lines printed per failed job.",
    )
    args = parser.parse_args(list(argv) if argv is not None else None)
    return watch_ci(
        WatchConfig(
            branch=args.branch,
            sha=args.sha,
            repo=args.repo,
            cwd=args.cwd,
            register_wait=args.register_wait,
            poll=args.poll,
            log_lines=args.log_lines,
        )
    )


if __name__ == "__main__":
    raise SystemExit(main())
