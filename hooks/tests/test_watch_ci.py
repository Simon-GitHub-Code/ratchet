import json
import sys
from collections.abc import Sequence
from pathlib import Path

import pytest

import watch_ci
from watch_ci import RunResult, WatchConfig, WatchDeps


class FakeClock:
    def __init__(self, start: float = 0.0) -> None:
        self.now = start
        self.slept: list[float] = []

    def __call__(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.slept.append(seconds)
        self.now += seconds


def test_default_runner_executes_command_and_handles_missing_binary(tmp_path: Path) -> None:
    ok = watch_ci.default_runner([sys.executable, "-c", "print('hi')"], tmp_path, capture=True)
    assert ok == RunResult(0, "hi\n", "")
    missing = watch_ci.default_runner(["/nonexistent-watch-ci-binary-xyz"], tmp_path, capture=True)
    assert missing.returncode == 127
    assert missing.stderr


def test_list_runs_handles_success_errors_and_bad_json(tmp_path: Path) -> None:
    calls: list[list[str]] = []

    def run_ok(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        calls.append(list(argv))
        payload = [{"databaseId": 1, "workflowName": "ci", "status": "completed"}, "ignored"]
        return RunResult(0, json.dumps(payload), "")

    runs, err = watch_ci.list_runs("feat/a", "abc123", repo="org/repo", cwd=tmp_path, run=run_ok)
    assert err is None
    assert len(runs) == 1
    assert calls[0][3:5] == ["-R", "org/repo"]

    def run_fail(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(1, "", "boom")

    runs, err = watch_ci.list_runs("feat/a", "abc123", cwd=tmp_path, run=run_fail)
    assert runs == []
    assert err == "gh run list failed: boom"

    def run_bad_json(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(0, "{bad", "")

    runs, err = watch_ci.list_runs("feat/a", "abc123", cwd=tmp_path, run=run_bad_json)
    assert runs == []
    assert err is not None
    assert "unreadable JSON" in err

    def run_not_list(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(0, "{}", "")

    runs, err = watch_ci.list_runs("feat/a", "abc123", cwd=tmp_path, run=run_not_list)
    assert runs == []
    assert err == "gh run list returned unexpected payload"


def test_watch_ci_resolves_git_branch_and_sha_errors(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    def detached(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        if "--abbrev-ref" in argv:
            return RunResult(0, "HEAD\n", "")
        return RunResult(0, "deadbeef\n", "")

    assert watch_ci.watch_ci(WatchConfig(cwd=tmp_path), WatchDeps(run=detached)) == 2
    assert "HEAD is detached" in capsys.readouterr().err

    def no_sha(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        if "--abbrev-ref" in argv:
            return RunResult(0, "feat/x\n", "")
        return RunResult(1, "", "no head")

    assert watch_ci.watch_ci(WatchConfig(cwd=tmp_path), WatchDeps(run=no_sha)) == 2
    assert "could not resolve commit SHA" in capsys.readouterr().err


def test_watch_ci_waits_for_registration_and_handles_no_runs_and_error(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    clock = FakeClock()

    def empty(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(0, "[]", "")

    cfg = WatchConfig(branch="feat/x", sha="1234567890", cwd=tmp_path, wait=5.0, poll=3.0)
    rc = watch_ci.watch_ci(cfg, WatchDeps(run=empty, clock=clock, sleep=clock.sleep))
    assert rc == 0
    assert clock.slept == [3.0, 2.0]
    assert "no workflow runs registered for feat/x@12345678" in capsys.readouterr().out

    def err_run(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(1, "", "")

    rc = watch_ci.watch_ci(cfg, WatchDeps(run=err_run, clock=FakeClock(), sleep=lambda _: None))
    assert rc == 2
    assert "exit 1" in capsys.readouterr().err


def test_watch_ci_watches_pending_runs_until_green(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    calls: list[list[str]] = []
    polls = iter(
        [
            [],
            [{"databaseId": 101, "workflowName": "ci", "status": "in_progress", "conclusion": ""}],
            [
                {
                    "databaseId": 101,
                    "workflowName": "ci",
                    "status": "completed",
                    "conclusion": "success",
                },
                {
                    "databaseId": 102,
                    "workflowName": "merge",
                    "status": "completed",
                    "conclusion": "skipped",
                },
            ],
        ]
    )
    clock = FakeClock()

    def run(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        calls.append(list(argv))
        if argv[:3] == ["gh", "run", "list"]:
            assert capture is True
            return RunResult(0, json.dumps(next(polls)), "")
        assert argv[:4] == ["gh", "run", "watch", "101"]
        assert capture is False
        return RunResult(0, "", "")

    cfg = WatchConfig(branch="feat/a", sha="abcdef12", cwd=tmp_path, wait=10.0, poll=2.0)
    rc = watch_ci.watch_ci(cfg, WatchDeps(run=run, clock=clock, sleep=clock.sleep))
    assert rc == 0
    assert clock.slept == [2.0]
    out = capsys.readouterr().out
    assert "watch-ci: ci (#101): success" in out
    assert "watch-ci: merge (#102): skipped" in out


def test_watch_ci_handles_failure_logs_log_lines_zero_and_relist_error(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    def run_failed(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        if argv[:3] == ["gh", "run", "list"]:
            payload = [
                {
                    "databaseId": 201,
                    "workflowName": "ci",
                    "status": "completed",
                    "conclusion": "failure",
                },
                {
                    "databaseId": True,
                    "workflowName": "",
                    "status": "completed",
                    "conclusion": "failure",
                },
            ]
            return RunResult(0, json.dumps(payload), "")
        assert argv[:4] == ["gh", "run", "view", "201"]
        return RunResult(0, "line1\nline2\nline3\n", "")

    cfg = WatchConfig(branch="feat/f", sha="deadbeef", cwd=tmp_path, log_lines=2)
    assert watch_ci.watch_ci(cfg, WatchDeps(run=run_failed)) == 1
    out = capsys.readouterr().out
    assert "watch-ci: ci (#201): failure" in out
    assert "watch-ci: workflow (#None): failure" in out
    assert "line2\nline3" in out
    assert "line1" not in out

    cfg_no_log = WatchConfig(branch="feat/f", sha="deadbeef", cwd=tmp_path, log_lines=0)
    assert watch_ci.watch_ci(cfg_no_log, WatchDeps(run=run_failed)) == 1
    assert "--- failed log" not in capsys.readouterr().out

    def run_view_err(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        if argv[:3] == ["gh", "run", "list"]:
            return RunResult(
                0,
                json.dumps(
                    [
                        {
                            "databaseId": 202,
                            "workflowName": "ci",
                            "status": "completed",
                            "conclusion": "timed_out",
                        }
                    ]
                ),
                "",
            )
        return RunResult(1, "", "log unavailable")

    assert watch_ci.watch_ci(cfg, WatchDeps(run=run_view_err)) == 1
    assert "log unavailable" in capsys.readouterr().out

    polls = iter(
        [
            RunResult(
                0,
                json.dumps(
                    [
                        {
                            "databaseId": 301,
                            "workflowName": "ci",
                            "status": "queued",
                            "conclusion": "",
                        }
                    ]
                ),
                "",
            ),
            RunResult(1, "", "network lost"),
        ]
    )

    def run_relist_err(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        if argv[:3] == ["gh", "run", "list"]:
            return next(polls)
        assert capture is False
        return RunResult(0, "", "")

    assert watch_ci.watch_ci(cfg, WatchDeps(run=run_relist_err)) == 2
    assert "network lost" in capsys.readouterr().err


def test_watch_ci_bounds_watch_passes_when_run_never_completes(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    watched = 0

    def run_stuck(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        nonlocal watched
        if argv[:3] == ["gh", "run", "list"]:
            assert capture is True
            return RunResult(
                0,
                json.dumps(
                    [
                        {
                            "databaseId": 401,
                            "workflowName": "ci",
                            "status": "in_progress",
                            "conclusion": "",
                        }
                    ]
                ),
                "",
            )
        watched += 1
        assert capture is False
        return RunResult(0, "", "")

    cfg = WatchConfig(branch="feat/s", sha="11112222", cwd=tmp_path)
    assert watch_ci.watch_ci(cfg, WatchDeps(run=run_stuck)) == 1
    assert watched == watch_ci.MAX_PASSES
    assert "in_progress" in capsys.readouterr().out


def test_main_parses_cli_arguments(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    seen: list[WatchConfig] = []

    def fake_watch(config: WatchConfig | None = None, _deps: WatchDeps | None = None) -> int:
        assert config is not None
        seen.append(config)
        return 0

    monkeypatch.setattr(watch_ci, "watch_ci", fake_watch)
    rc = watch_ci.main(
        [
            "--branch",
            "feat/cli",
            "--sha",
            "abcdef",
            "--repo",
            "org/repo",
            "--cwd",
            str(tmp_path),
            "--wait",
            "12",
            "--poll",
            "1.5",
            "--log-lines",
            "25",
        ]
    )
    assert rc == 0
    assert seen == [
        WatchConfig(
            branch="feat/cli",
            sha="abcdef",
            repo="org/repo",
            cwd=tmp_path,
            wait=12.0,
            poll=1.5,
            log_lines=25,
        )
    ]
