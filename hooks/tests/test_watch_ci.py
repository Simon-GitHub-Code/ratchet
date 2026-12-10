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


def test_watch_ci_returns_nonzero_when_zero_runs_register_and_handles_error(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    clock = FakeClock()

    def empty(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(0, "[]", "")

    cfg = WatchConfig(branch="feat/x", sha="1234567890", cwd=tmp_path, register_wait=5.0, poll=3.0)
    rc = watch_ci.watch_ci(cfg, WatchDeps(run=empty, clock=clock, sleep=clock.sleep))
    assert rc == 1
    assert clock.slept == [3.0, 2.0]
    assert "no workflow runs registered for feat/x@12345678" in capsys.readouterr().out

    def err_run(_argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        return RunResult(1, "", "")

    rc = watch_ci.watch_ci(cfg, WatchDeps(run=err_run, clock=FakeClock(), sleep=lambda _: None))
    assert rc == 2
    assert "exit 1" in capsys.readouterr().err


def test_watch_ci_watches_concurrent_runs_and_preserves_seen_failures(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    watched_ids: list[str] = []
    polls = iter(
        [
            [],
            [
                {
                    "databaseId": 101,
                    "workflowName": "ci",
                    "status": "in_progress",
                    "conclusion": "",
                },
                {"databaseId": 102, "workflowName": "lint", "status": "queued", "conclusion": ""},
                {"databaseId": True, "workflowName": "ignored", "status": "queued"},
            ],
            [
                {
                    "databaseId": 101,
                    "workflowName": "ci",
                    "status": "completed",
                    "conclusion": "success",
                },
                {
                    "databaseId": 102,
                    "workflowName": "lint",
                    "status": "completed",
                    "conclusion": "skipped",
                },
            ],
        ]
    )
    clock = FakeClock()

    def run(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        if argv[:3] == ["gh", "run", "list"]:
            assert capture is True
            return RunResult(0, json.dumps(next(polls)), "")
        assert argv[:3] == ["gh", "run", "watch"]
        assert capture is False
        watched_ids.append(argv[3])
        return RunResult(0, "", "")

    cfg = WatchConfig(branch="feat/a", sha="abcdef12", cwd=tmp_path, register_wait=10.0, poll=2.0)
    rc = watch_ci.watch_ci(cfg, WatchDeps(run=run, clock=clock, sleep=clock.sleep))
    assert rc == 0
    assert watched_ids == ["101", "102"]
    assert clock.slept == [2.0]
    out = capsys.readouterr().out
    assert "watch-ci: ci (#101): success" in out
    assert "watch-ci: lint (#102): skipped" in out


def test_watch_ci_never_drops_previous_runs_when_relist_returns_empty_or_partial(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    polls = iter(
        [
            [
                {
                    "databaseId": 501,
                    "workflowName": "ci",
                    "status": "completed",
                    "conclusion": "failure",
                },
                {
                    "databaseId": 502,
                    "workflowName": "e2e",
                    "status": "in_progress",
                    "conclusion": "",
                },
            ],
            [],
            [
                {
                    "databaseId": 502,
                    "workflowName": "e2e",
                    "status": "completed",
                    "conclusion": "success",
                },
                {
                    "databaseId": False,
                    "workflowName": "extra",
                    "status": "completed",
                    "conclusion": "success",
                },
            ],
        ]
    )
    clock = FakeClock()

    def run(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        if argv[:3] == ["gh", "run", "list"]:
            assert capture is True
            return RunResult(0, json.dumps(next(polls)), "")
        if argv[:3] == ["gh", "run", "watch"]:
            assert capture is False
            return RunResult(0, "", "")
        return RunResult(1, "", "")

    cfg = WatchConfig(branch="feat/p", sha="11223344", cwd=tmp_path, poll=1.0, log_lines=0)
    rc = watch_ci.watch_ci(cfg, WatchDeps(run=run, clock=clock, sleep=clock.sleep))
    assert rc == 1
    assert clock.slept == [1.0]
    out = capsys.readouterr().out
    assert "watch-ci: ci (#501): failure" in out
    assert "watch-ci: e2e (#502): success" in out


def test_watch_ci_prints_per_job_failure_cards_with_error_context_and_cap(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    jobs_payload = {
        "jobs": [
            "not-a-dict",
            {
                "name": "ok-job",
                "status": "completed",
                "conclusion": "success",
                "steps": [{"name": "Run", "status": "completed", "conclusion": "success"}],
            },
            {
                "name": "unit",
                "status": "completed",
                "conclusion": "failure",
                "steps": [
                    "bad-step",
                    {"name": "Checkout", "status": "completed", "conclusion": "success"},
                    {"name": "Run pytest", "status": "completed", "conclusion": "failure"},
                ],
            },
            {
                "name": "",
                "status": "in_progress",
                "conclusion": "",
                "steps": [
                    {"name": "", "status": "in_progress", "conclusion": ""},
                ],
            },
            {
                "name": "no-steps",
                "status": "completed",
                "conclusion": "cancelled",
                "steps": "not-a-list",
            },
            {
                "name": "all-steps-green",
                "status": "completed",
                "conclusion": "timed_out",
                "steps": [{"name": "Setup", "status": "completed", "conclusion": "success"}],
            },
        ]
    }
    log_text = (
        "unit\tRun pytest\tsetup ok\n"
        "unit\tRun pytest\tpanic: index out of range\n"
        "unit\tRun pytest\tnoise 1\n"
        "unit\tRun pytest\tnoise 2\n"
        "unit\tRun pytest\tnoise 3\n"
        "unit\tRun pytest\tfinal summary line\n"
        "job\tstep\tonly-one-line\n"
        "unrelated raw line"
    )

    def run(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
        assert capture is True
        if argv[:3] == ["gh", "run", "list"]:
            return RunResult(
                0,
                json.dumps(
                    [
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
                ),
                "",
            )
        if "--json" in argv:
            return RunResult(0, json.dumps(jobs_payload), "")
        return RunResult(0, log_text, "")

    cfg = WatchConfig(branch="feat/f", sha="deadbeef", cwd=tmp_path, log_lines=3)
    assert watch_ci.watch_ci(cfg, WatchDeps(run=run)) == 1
    out = capsys.readouterr().out
    assert "--- failed jobs for #201 (ci) ---" in out
    assert (
        "Job: unit\nStep: Run pytest\npanic: index out of range\nnoise 3\nfinal summary line" in out
    )
    assert "Job: job\nStep: unknown\nonly-one-line" in out
    assert "Job: no-steps\nStep: unknown" in out
    assert "Job: all-steps-green\nStep: unknown" in out
    assert "ok-job" not in out
    assert "watch-ci: workflow (#None): failure" in out

    cfg_zero = WatchConfig(branch="feat/f", sha="deadbeef", cwd=tmp_path, log_lines=0)
    assert watch_ci.watch_ci(cfg_zero, WatchDeps(run=run)) == 1
    out_zero = capsys.readouterr().out
    assert "Job: unit\nStep: Run pytest" in out_zero
    assert "panic: index out of range" not in out_zero


def test_watch_ci_handles_unmatched_job_logs_and_json_fallbacks(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    def make_runner(jobs_reply: RunResult, log_reply: RunResult) -> watch_ci.Runner:
        def runner(argv: Sequence[str], _cwd: Path, *, capture: bool) -> RunResult:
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
                                "conclusion": "failure",
                            }
                        ]
                    ),
                    "",
                )
            if "--json" in argv:
                return jobs_reply
            return log_reply

        return runner

    cfg = WatchConfig(branch="feat/f", sha="deadbeef", cwd=tmp_path, log_lines=2)

    single_job = RunResult(
        0,
        json.dumps(
            {
                "jobs": [
                    {
                        "name": "build",
                        "status": "completed",
                        "conclusion": "failure",
                        "steps": [
                            {"name": "Compile", "status": "completed", "conclusion": "failure"}
                        ],
                    }
                ]
            }
        ),
        "",
    )
    assert (
        watch_ci.watch_ci(
            cfg, WatchDeps(run=make_runner(single_job, RunResult(0, "a\nb\nc\n", "")))
        )
        == 1
    )
    out = capsys.readouterr().out
    assert "Job: build\nStep: Compile\nb\nc" in out

    two_jobs = RunResult(
        0,
        json.dumps(
            {
                "jobs": [
                    {"name": "j1", "status": "completed", "conclusion": "failure", "steps": []},
                    {"name": "j2", "status": "completed", "conclusion": "failure", "steps": []},
                ]
            }
        ),
        "",
    )
    assert (
        watch_ci.watch_ci(
            cfg, WatchDeps(run=make_runner(two_jobs, RunResult(1, "", "log unavailable")))
        )
        == 1
    )
    out2 = capsys.readouterr().out
    assert "Job: j1\nStep: unknown" in out2
    assert "Job: j2\nStep: unknown" in out2
    assert "log unavailable" in out2

    for bad_jobs in [
        RunResult(1, "", "forbidden"),
        RunResult(0, "{bad", ""),
        RunResult(0, json.dumps({"jobs": "nope"}), ""),
        RunResult(0, json.dumps({"jobs": []}), ""),
    ]:
        assert (
            watch_ci.watch_ci(
                cfg, WatchDeps(run=make_runner(bad_jobs, RunResult(0, "line1\nline2\nline3\n", "")))
            )
            == 1
        )
        fb = capsys.readouterr().out
        assert "--- failed log for #202 (ci) ---" in fb
        assert "line2\nline3" in fb
        assert "line1" not in fb

    assert (
        watch_ci.watch_ci(
            WatchConfig(branch="feat/f", sha="deadbeef", cwd=tmp_path, log_lines=0),
            WatchDeps(run=make_runner(RunResult(1, "", ""), RunResult(0, "x\n", ""))),
        )
        == 1
    )
    assert "--- failed log" not in capsys.readouterr().out


def test_watch_ci_bounds_watch_passes_and_handles_relist_error(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    watched = 0
    clock = FakeClock()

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

    cfg = WatchConfig(branch="feat/s", sha="11112222", cwd=tmp_path, poll=0.0)
    assert watch_ci.watch_ci(cfg, WatchDeps(run=run_stuck, clock=clock, sleep=clock.sleep)) == 1
    assert watched == watch_ci.MAX_PASSES
    assert clock.slept == []
    assert "in_progress" in capsys.readouterr().out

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


def test_main_parses_register_wait_and_legacy_wait_alias(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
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
            "--register-wait",
            "45",
            "--poll",
            "1.5",
            "--log-lines",
            "25",
        ]
    )
    assert rc == 0
    rc_alias = watch_ci.main(["--wait", "12"])
    assert rc_alias == 0
    assert seen == [
        WatchConfig(
            branch="feat/cli",
            sha="abcdef",
            repo="org/repo",
            cwd=tmp_path,
            register_wait=45.0,
            poll=1.5,
            log_lines=25,
        ),
        WatchConfig(register_wait=12.0),
    ]

    with pytest.raises(SystemExit) as exc:
        watch_ci.main(["--help"])
    assert exc.value.code == 0
    help_text = capsys.readouterr().out
    assert "--register-wait" in help_text
    assert "--wait" in help_text
    assert "does not cap total CI watch duration" in help_text


def test_parse_failure_cards_and_transient_classification() -> None:
    assert watch_ci.parse_failure_cards("") == []
    assert watch_ci.parse_failure_cards("   \n") == []
    assert watch_ci.parse_failure_cards("plain failure output") == [
        {"job": "ci", "step": "unknown", "excerpt": "plain failure output"}
    ]
    structured = (
        "watch-ci: ci (#99): failure\n"
        "--- failed jobs for #99 (ci) ---\n"
        "Job: lint\n"
        "Step: Check style\n"
        "E501 line too long\n"
        "--- failed jobs for #100 (ci) ---\n"
        "Job: test\n"
        "Step: Run suite\n"
        "AssertionError: expected 1\n"
    )
    assert watch_ci.parse_failure_cards(structured) == [
        {"job": "lint", "step": "Check style", "excerpt": "E501 line too long"},
        {"job": "test", "step": "Run suite", "excerpt": "AssertionError: expected 1"},
    ]
    assert watch_ci.is_transient_failure("runner lost communication with the server") is True
    assert watch_ci.is_transient_failure("fatal: Unable to create .git/index.lock") is True
    assert watch_ci.is_transient_failure("AssertionError: expected 2 got 1") is False
