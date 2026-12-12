import contextlib
import io
import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Self

import pytest

import adapter
import budget
import lowered
import machine
from tests.repos import branch, commit, repository, write

THRESHOLDS = """# thresholds
[py.coverage.core]
line = 90.0

[ceilings.seconds]
tier0 = 60
tier1 = 600
"""


def test_thresholds_only_rise_and_ceilings_only_fall() -> None:
    before = lowered.flatten(
        {"py": {"coverage": {"line": 90.0}}, "ceilings": {"seconds": {"tier1": 600}}}
    )
    same = lowered.loosened(before, before)
    assert same == []
    tighter = {"py.coverage.line": 95.0, "ceilings.seconds.tier1": 500.0}
    assert lowered.loosened(before, tighter) == []
    looser = {"py.coverage.line": 80.0, "ceilings.seconds.tier1": 700.0}
    assert lowered.loosened(before, looser) == [
        "ceilings.seconds.tier1: ceiling raised from 600.0 to 700.0",
        "py.coverage.line: lowered from 90.0 to 80.0",
    ]
    assert lowered.loosened(before, {}) == [
        "ceilings.seconds.tier1: removed (was 600.0)",
        "py.coverage.line: removed (was 90.0)",
    ]
    assert lowered.lowered(before, looser) == lowered.loosened(before, looser)


def test_ceiling_is_read_from_the_ceilings_table() -> None:
    assert budget.ceiling_of(THRESHOLDS, "tier1") == 600.0
    assert budget.ceiling_of(THRESHOLDS, "tier2") is None
    assert budget.ceiling_of("", "tier0") is None
    assert budget.ceiling_of("[ceilings.seconds", "tier0") is None
    assert budget.ceiling_of("[ceilings.seconds]\ntier0 = true\n", "tier0") is None
    assert budget.ceiling_of("[ceilings]\nseconds = 3\n", "tier0") is None


def test_with_ceiling_adds_replaces_and_keeps_other_tables() -> None:
    added = budget.with_ceiling("[py.coverage.core]\nline = 90.0\n", "tier0", 90.0)
    assert added == "[py.coverage.core]\nline = 90.0\n\n[ceilings.seconds]\ntier0 = 90\n"
    assert budget.with_ceiling("", "tier0", 90.0) == "[ceilings.seconds]\ntier0 = 90\n"
    replaced = budget.with_ceiling(THRESHOLDS, "tier1", 450.0)
    assert budget.ceiling_of(replaced, "tier1") == 450.0
    assert budget.ceiling_of(replaced, "tier0") == 60.0
    extended = budget.with_ceiling(THRESHOLDS + "\n[py.mutation]\nscore = 1.0\n", "tier2", 3000.0)
    assert budget.ceiling_of(extended, "tier2") == 3000.0
    assert budget.ceiling_of(extended, "tier0") == 60.0
    assert lowered.flatten(__import__("tomllib").loads(extended))["py.mutation.score"] == 1.0


def test_a_ceiling_is_only_ever_lowered() -> None:
    assert budget.DEFAULT_HEADROOM == 1.25
    assert budget.MIN_RUNS == 5
    assert budget.MAX_RUNS == 10
    assert budget.LOWER_SHARE == 0.8
    assert not hasattr(budget, "TIER_BUDGETS")
    assert budget.lowered_ceiling(None, 100.0, 1.25) == 125.0
    assert budget.lowered_ceiling(200.0, 100.0, 1.25) == 125.0
    assert budget.lowered_ceiling(125.0, 100.0, 1.25) is None
    assert budget.lowered_ceiling(110.0, 100.0, 1.25) is None
    assert budget.lowered_ceiling(None, 0.4, 1.25) == 1.0
    assert budget.lowered_ceiling(None, 4.0, 1.25) == 5.0


@pytest.mark.parametrize(
    ("outcome", "status", "verdict"),
    [
        (budget.Outcome("tier0", 10.0, 60.0, 0), "green", 0),
        (budget.Outcome("tier0", 61.0, 60.0, 0), "red", 1),
        (budget.Outcome("tier0", 61.0, None, 0), "unbounded", 0),
        (budget.Outcome("tier0", 10.0, 60.0, 3), "failed", 3),
        (budget.Outcome("tier0", 61.0, 60.0, 3), "failed", 3),
    ],
)
def test_outcome_status_and_verdict(outcome: budget.Outcome, status: str, verdict: int) -> None:
    assert outcome.status == status
    assert outcome.verdict == verdict
    assert outcome.line().endswith(status)


def test_a_ceiling_passed_on_a_pull_request_is_reported_and_does_not_block() -> None:
    over = budget.Outcome("tier0", 61.0, 60.0, 0, blocks=False)
    assert (over.status, over.verdict) == ("red", 0)
    assert over.line() == (
        "ratchet-budget: tier0 took 61.0s (ceiling 60s): red, reported and not blocking"
        " (--over report)"
    )
    failed = budget.Outcome("tier0", 61.0, 60.0, 3, blocks=False)
    assert (failed.verdict, failed.line().endswith(": failed")) == (3, True)
    under = budget.Outcome("tier0", 10.0, 60.0, 0, blocks=False)
    assert (under.verdict, under.line().endswith(": green")) == (0, True)


def test_a_green_run_says_its_share_of_the_ceiling_and_warns_from_75_percent() -> None:
    quiet = budget.Outcome("bite-all", 30.0, 100.0, 0)
    assert quiet.line() == "ratchet-budget: bite-all took 30.0s (ceiling 100s, 30% used): green"
    assert not quiet.near
    assert budget.Outcome("bite-all", 75.0, 100.0, 0).near
    assert not budget.Outcome("bite-all", 101.0, 100.0, 0).near, "red is not a warning"
    assert not budget.Outcome("bite-all", 90.0, 100.0, 1).near, "a failed command is not green"


def test_main_warns_on_a_green_run_near_its_ceiling_and_stays_green(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "quality").mkdir()
    (tmp_path / "quality/thresholds.toml").write_text(
        budget.with_ceiling("", "bite-all", 100.0), encoding="utf-8"
    )
    command = ["--", sys.executable, "-c", "pass"]
    monkeypatch.setattr(budget, "timed", lambda _command, _cwd: (90.0, 0))
    assert budget.main(["budget", "bite-all", "--root", str(tmp_path), *command]) == 0
    out = capsys.readouterr().out
    assert "(ceiling 100s, 90% used): green" in out
    assert "::warning title=ratchet-budget::ratchet-budget: bite-all used 90%" in out
    monkeypatch.setattr(budget, "timed", lambda _command, _cwd: (74.0, 0))
    assert budget.main(["budget", "bite-all", "--root", str(tmp_path), *command]) == 0
    assert "::warning" not in capsys.readouterr().out


def test_a_gate_in_ci_is_held_to_the_lower_of_its_own_ceiling_and_its_tier_s() -> None:
    assert budget.held(THRESHOLDS, "test", "tier1") == (600.0, "tier1")
    assert budget.held(THRESHOLDS, "test", None) == (None, None)
    assert budget.held(THRESHOLDS, "test", "tier2") == (None, None)
    own = budget.with_ceiling(THRESHOLDS, "test", 90.0)
    assert budget.held(own, "test", "tier1") == (90.0, None)
    assert budget.held(budget.with_ceiling(own, "tier1", 30.0), "test", "tier1") == (30.0, "tier1")


def test_main_holds_a_gate_to_its_tier_and_only_reports_when_told(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "quality").mkdir()
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.write_text(budget.with_ceiling(THRESHOLDS, "tier1", 0.0), encoding="utf-8")
    argv = ["budget", "test", "--root", str(tmp_path), "--tier", "tier1", "--report", "t.jsonl"]
    command = ["--", sys.executable, "-c", "pass"]
    assert budget.main([*argv, *command]) == 1
    blocked = capsys.readouterr().out
    assert "(ceiling 0s of tier1): red\n" in blocked
    assert "::warning" not in blocked, "a red that blocks needs no annotation"
    assert budget.main([*argv, "--over", "report", *command]) == 0
    reported = capsys.readouterr().out
    assert "(ceiling 0s of tier1): red, reported and not blocking" in reported
    assert "::warning title=ratchet-budget::ratchet-budget: test took" in reported
    records = [json.loads(line) for line in (tmp_path / "t.jsonl").read_text().splitlines()]
    assert [(r["ceiling"], r["status"], r["exit"]) for r in records] == [(0.0, "red", 0)] * 2
    assert budget.main([*argv, "--set", *command]) == 1
    assert "needs 5 green runs to set, has 0" in capsys.readouterr().out
    assert budget.ceiling_of(thresholds.read_text(), "test") is None
    assert budget.ceiling_of(thresholds.read_text(), "tier1") == 0.0


def proof_argv(root: Path, key: str = "bite") -> list[str]:
    return ["budget", key, "--root", str(root), "--tier", "tier1"]


PRINT = ["--", sys.executable, "-c", "print('bite: fallback: x; proving every gate')"]


def test_the_pull_request_proof_is_held_to_its_own_ceiling_never_above_bite_all_and_never_unbounded(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "quality").mkdir()
    thresholds = tmp_path / "quality/thresholds.toml"
    tier1_only = budget.with_ceiling("", "tier1", 0.0)
    thresholds.write_text(tier1_only, encoding="utf-8")
    argv = proof_argv(tmp_path)
    assert budget.main([*argv, *PRINT]) == 1, "with neither key recorded it is held to its tier's"
    assert "(ceiling 0s of tier1): red" in capsys.readouterr().out
    full = budget.with_ceiling(tier1_only, "bite-all", 1000.0)
    thresholds.write_text(full, encoding="utf-8")
    assert budget.main([*argv, *PRINT]) == 0
    assert "(ceiling 1000s of bite-all" in capsys.readouterr().out
    thresholds.write_text(budget.with_ceiling(full, "bite", 0.0), encoding="utf-8")
    assert budget.main([*argv, *PRINT]) == 1, "its own ceiling holds it when it is recorded"
    assert "(ceiling 0s)" in capsys.readouterr().out
    thresholds.write_text(budget.with_ceiling(full, "bite", 5000.0), encoding="utf-8")
    assert budget.main([*argv, *PRINT]) == 0
    assert "(ceiling 1000s of bite-all" in capsys.readouterr().out, "never above bite-all's"


def test_set_never_records_the_pull_request_proof_s_ceiling(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "quality").mkdir()
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.write_text(budget.with_ceiling("", "tier1", 600.0), encoding="utf-8")
    command = ["--", sys.executable, "-c", "pass"]
    assert budget.main(["budget", "bite", "--root", str(tmp_path), "--set", *command]) == 0
    assert "the owner records ceilings.seconds.bite by hand" in capsys.readouterr().out
    assert budget.ceiling_of(thresholds.read_text(encoding="utf-8"), "bite") is None


def test_a_command_cannot_claim_a_longer_ceiling_by_what_it_prints(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "quality").mkdir()
    text = budget.with_ceiling(budget.with_ceiling("", "tier1", 0.0), "bite-all", 1000.0)
    (tmp_path / "quality/thresholds.toml").write_text(text, encoding="utf-8")
    assert budget.main([*proof_argv(tmp_path, "test"), *PRINT]) == 1
    assert "(ceiling 0s of tier1): red" in capsys.readouterr().out


def test_a_command_whose_output_is_not_utf_8_is_timed_and_does_not_crash(
    tmp_path: Path,
) -> None:
    (tmp_path / "quality").mkdir()
    command = ["--", sys.executable, "-c", "import sys; sys.stdout.buffer.write(b'\\xff\\xfe\\n')"]
    assert budget.main(["budget", "test", "--root", str(tmp_path), *command]) == 0


def write_timing(path: Path, entries: list[dict[str, object]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(entry) + "\n" for entry in entries), encoding="utf-8")


def test_main_times_a_command_reports_and_sets_from_five_to_ten_runs_without_floor(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "quality").mkdir()
    without_tier0 = THRESHOLDS.replace("tier0 = 60\n", "")
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.write_text(without_tier0, encoding="utf-8")
    timing_path = tmp_path / "timing/tier0.jsonl"
    prior = [
        {"key": "tier0", "seconds": 2.0, "status": "unbounded", "exit": 0} for _ in range(3)
    ] + [
        {"kind": "tier", "key": "tier0", "seconds": 99.0, "status": "green", "exit": 0},
        {"key": "tier0", "seconds": 99.0, "status": "red", "exit": 0},
        {"key": "tier0", "seconds": 99.0, "status": "green", "exit": 1},
        {"key": "tier0", "seconds": -1.0, "status": "green", "exit": 0},
        {"key": "tier0", "seconds": True, "status": "green", "exit": 0},
        {"key": "other", "seconds": 99.0, "status": "green", "exit": 0},
    ]
    write_timing(timing_path, prior)
    monkeypatch.setattr(budget, "timed", lambda _command, _cwd: (1.6, 0))
    argv = [
        "budget",
        "tier0",
        "--root",
        str(tmp_path),
        "--report",
        "timing/tier0.jsonl",
        "--set",
        "--",
        "ignored",
    ]
    assert budget.main(argv) == 0
    out = capsys.readouterr().out
    assert "ratchet-budget: tier0 took" in out
    assert "ceilings.seconds.tier0 needs 5 green runs to set, has 4" in out
    assert budget.ceiling_of(thresholds.read_text(), "tier0") is None

    assert budget.main(argv) == 0
    out = capsys.readouterr().out
    assert "ceilings.seconds.tier0 set to 3" in out
    assert budget.ceiling_of(thresholds.read_text(), "tier0") == 3.0

    assert budget.main(argv) == 0
    assert "set to" not in capsys.readouterr().out, "a ceiling is set only when it lowers"

    many = [
        {"key": "tier0", "seconds": 100.0, "status": "green", "exit": 0},
        *({"key": "tier0", "seconds": 1.0, "status": "green", "exit": 0} for _ in range(10)),
    ]
    write_timing(timing_path, many)
    assert (
        budget.main(
            ["budget", "tier0", "--root", str(tmp_path), "--report", "timing/tier0.jsonl", "--set"]
        )
        == 0
    )
    assert "ceilings.seconds.tier0 set to 2" in capsys.readouterr().out
    assert budget.ceiling_of(thresholds.read_text(), "tier0") == 2.0

    monkeypatch.undo()
    failing = [
        "budget",
        "tier0",
        "--root",
        str(tmp_path),
        "--set",
        "--",
        sys.executable,
        "-c",
        "raise SystemExit(4)",
    ]
    assert budget.main(failing) == 4
    over = budget.with_ceiling("", "tiny", 0.0)
    thresholds.write_text(over, encoding="utf-8")
    assert (
        budget.main(["budget", "tiny", "--root", str(tmp_path), "--", sys.executable, "-c", "pass"])
        == 1
    )


def test_set_without_command_reads_default_timing_log_and_skips_bite(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "quality").mkdir()
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.write_text("", encoding="utf-8")
    timing = tmp_path / ".ratchet/timing.jsonl"
    write_timing(
        timing,
        [
            {"key": "bite-all", "seconds": s, "status": "green", "exit": 0}
            for s in (10.0, 12.0, 11.0, 14.0)
        ],
    )
    assert budget.main(["budget", "bite-all", "--root", str(tmp_path), "--set"]) == 0
    assert "needs 5 green runs to set, has 4" in capsys.readouterr().out
    assert budget.ceiling_of(thresholds.read_text(), "bite-all") is None

    write_timing(
        timing,
        [
            {"key": "bite-all", "seconds": s, "status": "green", "exit": 0}
            for s in (10.0, 12.0, 11.0, 14.0, 16.0)
        ],
    )
    assert budget.main(["budget", "bite-all", "--root", str(tmp_path), "--set"]) == 0
    assert "ceilings.seconds.bite-all set to 20" in capsys.readouterr().out
    assert budget.ceiling_of(thresholds.read_text(), "bite-all") == 20.0

    assert budget.main(["budget", "bite", "--root", str(tmp_path), "--set"]) == 0
    assert "the owner records ceilings.seconds.bite by hand" in capsys.readouterr().out


def test_green_run_offers_lowering_when_five_runs_fit_at_most_80_percent(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "quality").mkdir()
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.write_text(budget.with_ceiling("", "bite-all", 100.0), encoding="utf-8")
    timing = tmp_path / "t.jsonl"
    monkeypatch.setattr(budget, "timed", lambda _command, _cwd: (10.0, 0))
    argv = ["budget", "bite-all", "--root", str(tmp_path), "--report", "t.jsonl", "--", "x"]
    for _ in range(4):
        assert budget.main(argv) == 0
        assert "can be lowered" not in capsys.readouterr().out

    assert budget.main(argv) == 0
    out = capsys.readouterr().out
    assert (
        "ratchet-budget: ceilings.seconds.bite-all can be lowered from 100s to 13s (5 green runs)"
        in out
    )
    assert budget.lowering_offers("", timing) == []
    assert budget.lowering_offers(thresholds.read_text(), timing) == [("bite-all", 100.0, 13.0, 5)]

    thresholds.write_text(budget.with_ceiling("", "bite-all", 15.0), encoding="utf-8")
    assert budget.main(argv) == 0
    assert "can be lowered" not in capsys.readouterr().out
    assert budget.lowering_offers(thresholds.read_text(), timing) == []


def test_blocking_overrun_excuses_only_when_machine_explains_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "quality").mkdir()
    (tmp_path / "quality/thresholds.toml").write_text(
        budget.with_ceiling("", "bite-all", 100.0), encoding="utf-8"
    )
    recorded: list[machine.Machine] = []

    class FakeMonitor:
        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        @contextlib.contextmanager
        def spawning(self) -> object:
            yield

        def register(self, _pid: int) -> None:
            pass

        def unregister(self, _pid: int) -> None:
            pass

        def result(self) -> machine.Machine:
            return recorded[-1]

    monkeypatch.setattr(machine, "Monitor", FakeMonitor)
    argv = [
        "budget",
        "bite-all",
        "--tier",
        "tier2",
        "--root",
        str(tmp_path),
        "--report",
        "t.jsonl",
        "--",
        sys.executable,
        "-c",
        "pass",
    ]

    orig_timed = budget.timed

    def run_with(seconds: float, m_val: float, *, read_ok: bool) -> tuple[int, str]:
        recorded.append(machine.Machine(4, 1.0, m_val, m_val, m_val, read_ok))

        def fake_timed(cmd: list[str], cwd: Path) -> tuple[float, int]:
            _, code = orig_timed(cmd, cwd)
            return seconds, code

        monkeypatch.setattr(budget, "timed", fake_timed)
        code = budget.main(argv)
        return code, capsys.readouterr().out

    code, out = run_with(120.0, 1.5, read_ok=True)
    assert code == 0
    assert "not judged: the machine" in out
    assert "::warning title=ratchet-budget::" in out
    assert json.loads((tmp_path / "t.jsonl").read_text().splitlines()[-1])["status"] == "not judged"

    code_low_m, out_low_m = run_with(120.0, 1.05, read_ok=True)
    assert code_low_m == 1
    assert ": red\n" in out_low_m

    code_small_m, out_small_m = run_with(120.0, 1.15, read_ok=True)
    assert code_small_m == 1
    assert ": red\n" in out_small_m

    code_unread, out_unread = run_with(120.0, 2.0, read_ok=False)
    assert code_unread == 1
    assert ": red\n" in out_unread


def test_parse_requires_the_separator_and_a_command() -> None:
    with pytest.raises(SystemExit):
        budget.parse(["budget", "tier0"])
    assert budget.main(["budget", "tier0", "--"]) == 2


def test_budget_records_machine_and_keeps_exit3_beside_detached_work(tmp_path: Path) -> None:
    detached = tmp_path / "detached.pid"
    script = (
        "import os, pathlib, sys, time\n"
        "if os.fork() == 0:\n"
        "    os.setsid()\n"
        "    pathlib.Path(sys.argv[1]).write_text(str(os.getpid()))\n"
        "    time.sleep(0.2)\n"
        "    os._exit(0)\n"
        "time.sleep(0.05)\n"
        "sys.exit(3)\n"
    )
    argv = [
        "budget",
        "lint",
        "--root",
        str(tmp_path),
        "--report",
        "t.jsonl",
        "--",
        sys.executable,
        "-c",
        script,
        str(detached),
    ]
    try:
        assert budget.main(argv) == 3
        [record] = [json.loads(line) for line in (tmp_path / "t.jsonl").read_text().splitlines()]
        assert (record["exit"], record["status"]) == (3, "failed")
        assert {"cores", "load", "k", "share", "m", "machine_read"} <= set(record)
        assert isinstance(record["machine_read"], bool)
    finally:
        if detached.is_file():
            with contextlib.suppress(ProcessLookupError, ValueError):
                os.kill(int(detached.read_text()), 9)


def test_budget_timed_direct_and_interrupt_handling(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seconds, code = budget.timed([sys.executable, "-c", "pass"], tmp_path)
    assert seconds >= 0.0
    assert code == 0

    monkeypatch.setattr(budget, "timed", lambda _command, _cwd: (0.1, 0))
    argv = ["budget", "lint", "--root", str(tmp_path), "--report", "m.jsonl", "--", "x"]
    assert budget.main(argv) == 0
    [mocked] = [json.loads(line) for line in (tmp_path / "m.jsonl").read_text().splitlines()]
    assert mocked["machine_read"] is False

    monkeypatch.undo()
    orig_popen = subprocess.Popen

    class InterruptedPopen(orig_popen):
        raised = False

        def wait(self, timeout: float | None = None) -> int:
            if not self.raised:
                self.raised = True
                raise KeyboardInterrupt
            return super().wait(timeout)

    monkeypatch.setattr(subprocess, "Popen", InterruptedPopen)
    with pytest.raises(KeyboardInterrupt):
        budget.timed([sys.executable, "-c", "import time; time.sleep(30)"], tmp_path)


def test_codex_hooks_merge_once_and_keep_what_is_there() -> None:
    root = Path("/plugins/ratchet")
    merged = adapter.codex_hooks({"hooks": {"SessionStart": [{"hooks": [{"command": "x"}]}]}}, root)
    hooks = merged["hooks"]
    assert isinstance(hooks, dict)
    assert len(hooks["SessionStart"]) == 2
    assert hooks["PreToolUse"][0]["matcher"] == adapter.MATCHER
    assert "/plugins/ratchet/hooks/guard.py" in hooks["PreToolUse"][0]["hooks"][0]["command"]
    again = adapter.codex_hooks(merged, root)
    assert again == merged
    assert adapter.codex_hooks({"other": 1}, root)["other"] == 1


def test_codex_hooks_treats_a_shapeless_entry_as_empty() -> None:
    root = Path("/plugins/ratchet")
    shapeless = {"hooks": {"PreToolUse": ["not a dict", {"hooks": "not a list"}]}}
    merged = adapter.codex_hooks(shapeless, root)
    hooks = merged["hooks"]
    assert isinstance(hooks, dict)
    assert len(hooks["PreToolUse"]) == 3
    assert hooks["PreToolUse"][-1]["matcher"] == adapter.MATCHER


def test_the_codex_entries_run_the_guard_and_session_hook_without_the_environment() -> None:
    root = Path("/plugins/ratchet")
    hooks = adapter.codex_hooks({}, root)["hooks"]
    assert isinstance(hooks, dict)
    commands = [hooks[event][0]["hooks"][0]["command"] for event in ("PreToolUse", "SessionStart")]
    assert commands == [
        'python3 -E -s "/plugins/ratchet/hooks/guard.py"',
        'python3 -E -s "/plugins/ratchet/hooks/session.py"',
    ]


def test_an_installed_codex_entry_with_the_bare_interpreter_is_replaced_not_joined() -> None:
    root = Path("/plugins/ratchet")
    bare = {
        "hooks": {
            "PreToolUse": [
                {
                    "matcher": adapter.MATCHER,
                    "hooks": [{"command": 'python3 "/plugins/ratchet/hooks/guard.py"'}],
                }
            ],
            "SessionStart": [
                {"hooks": [{"command": 'python3 "/plugins/ratchet/hooks/session.py"'}]}
            ],
        }
    }
    hooks = adapter.codex_hooks(bare, root)["hooks"]
    assert isinstance(hooks, dict)
    assert [len(hooks[event]) for event in ("PreToolUse", "SessionStart")] == [1, 1]
    assert hooks["PreToolUse"][0]["hooks"][0]["command"].startswith("python3 -E -s ")


def test_codex_hooks_replaces_an_older_ratchet_path_and_strips_ratchet_cleanly(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    stale = {
        "other": 1,
        "hooks": {
            "PreToolUse": [
                "not a dict",
                {
                    "matcher": adapter.MATCHER,
                    "hooks": [
                        "not a dict",
                        {"command": 'python3 -E -s "/old/marketplaces/ratchet/hooks/guard.py"'},
                    ],
                },
            ],
            "SessionStart": [
                {"hooks": [{"command": 'python3 "/old/marketplaces/ratchet/hooks/session.py"'}]},
                {"hooks": [{"command": "custom-session-hook"}]},
            ],
        },
    }
    upgraded = adapter.codex_hooks(stale, Path("/cache/ratchet/0.15.9"))
    hooks = upgraded["hooks"]
    assert isinstance(hooks, dict)
    assert len(hooks["PreToolUse"]) == 2
    assert hooks["PreToolUse"][1]["hooks"][1]["command"] == (
        'python3 -E -s "/cache/ratchet/0.15.9/hooks/guard.py"'
    )
    assert len(hooks["SessionStart"]) == 2
    assert hooks["SessionStart"][0]["hooks"][0]["command"] == (
        'python3 -E -s "/cache/ratchet/0.15.9/hooks/session.py"'
    )

    cleaned = adapter.codex_hooks_without_ratchet(upgraded)
    assert cleaned["other"] == 1
    assert cleaned["hooks"] == {
        "PreToolUse": ["not a dict", {"matcher": adapter.MATCHER, "hooks": ["not a dict"]}],
        "SessionStart": [{"hooks": [{"command": "custom-session-hook"}]}],
    }
    only_ratchet = adapter.codex_hooks({}, Path("/cache/ratchet/0.15.9"))
    assert adapter.codex_hooks_without_ratchet(only_ratchet) == {"hooks": {}}
    assert adapter.codex_hooks_without_ratchet({"hooks": {"PreToolUse": "bad"}}) == {
        "hooks": {"PreToolUse": "bad"}
    }
    assert adapter.codex_hooks_without_ratchet({"other": 1}) == {"other": 1}

    home = tmp_path / "home"
    assert adapter.main(["adapter", "claude", "--home", str(home), "--remove"]) == 0
    assert "nothing to remove" in capsys.readouterr().out
    assert adapter.main(["adapter", "codex", "--home", str(home), "--remove"]) == 0
    assert "absent, nothing to remove" in capsys.readouterr().out
    hooks_file = home / adapter.CODEX_HOOKS
    hooks_file.parent.mkdir(parents=True)
    hooks_file.write_text(json.dumps(only_ratchet), encoding="utf-8")
    assert adapter.main(["adapter", "codex", "--home", str(home), "--remove"]) == 0
    assert json.loads(hooks_file.read_text(encoding="utf-8")) == {"hooks": {}}
    assert "updated" in capsys.readouterr().out

    clone = tmp_path / "marketplace-ratchet"
    clone.mkdir()
    (clone / adapter.CODEX_MARKETPLACE_MARKER).write_text("{}\n", encoding="utf-8")
    assert (
        adapter.main(
            ["adapter", "codex", "--home", str(home), "--plugin-root", str(clone), "--apply"]
        )
        == 1
    )
    assert "marketplace clone" in capsys.readouterr().out


@pytest.mark.parametrize("name", ["pi", "opencode"])
def test_the_typescript_adapters_invoke_ratchet_without_python(name: str) -> None:
    source = (adapter.PLUGIN_ROOT / f"adapters/{name}/ratchet-guard.ts").read_text(encoding="utf-8")
    assert "python3" not in source
    assert "ratchet-hook.sh" in source
    assert "process.env.RATCHET_BIN" in source


def test_adapter_main_without_apply_only_prints_the_steps(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    home = tmp_path / "home"
    assert adapter.main(["adapter", "codex", "--home", str(home)]) == 0
    assert "docs/harness/" in capsys.readouterr().out
    assert not home.exists()


def test_opencode_plugin_fills_the_root_and_adapter_writes_files(tmp_path: Path) -> None:
    template = (adapter.PLUGIN_ROOT / adapter.OPENCODE_TEMPLATE).read_text(encoding="utf-8")
    assert adapter.PLACEHOLDER in template
    filled = adapter.opencode_plugin(template, Path("/p/ratchet"))
    assert adapter.PLACEHOLDER not in filled
    assert '"/p/ratchet"' in filled
    home = tmp_path / "home"
    assert adapter.main(["adapter", "opencode", "--home", str(home), "--apply"]) == 0
    written = (home / adapter.OPENCODE_PLUGIN).read_text(encoding="utf-8")
    assert adapter.PLUGIN_ROOT.as_posix() in written
    assert adapter.main(["adapter", "codex", "--home", str(home), "--apply"]) == 0
    hooks = json.loads((home / adapter.CODEX_HOOKS).read_text(encoding="utf-8"))["hooks"]
    assert set(hooks) == {"PreToolUse", "SessionStart"}
    for harness in ("claude", "grok", "pi"):
        assert adapter.main(["adapter", harness, "--home", str(home), "--apply"]) == 0
        assert adapter.steps(harness, Path("/p"), home)[-1].startswith("see docs/harness/")


def test_lowered_main_against_a_real_repository(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(tmp_path)
    assert lowered.main(["x", "--root", str(root)]) == 1
    assert capsys.readouterr().out == "quality/thresholds.toml: missing\n"
    write(root, "quality/thresholds.toml", THRESHOLDS)
    assert lowered.main(["x", "--root", str(root)]) == 0
    assert "no base commit yet" in capsys.readouterr().out
    commit(root, "chore(quality): thresholds")
    branch(root)
    write(root, "quality/thresholds.toml", THRESHOLDS.replace("90.0", "80.0"))
    assert lowered.main(["x", "--root", str(root)]) == 1
    assert "py.coverage.core.line: lowered from 90.0 to 80.0" in capsys.readouterr().out
    write(root, "quality/thresholds.toml", THRESHOLDS.replace("90.0", "95.0"))
    assert lowered.main(["x", "--root", str(root)]) == 0
    fresh = repository(tmp_path / "fresh") if (tmp_path / "fresh").mkdir() is None else root
    commit(fresh, "feat(core): second")
    write(fresh, "quality/thresholds.toml", THRESHOLDS)
    assert lowered.main(["x", "--root", str(fresh)]) == 0
    assert "is new at" in capsys.readouterr().out


def test_a_true_flag_turned_off_or_dropped_is_a_loosening() -> None:
    before = lowered.flatten({"rs": {"coverage": {"domain": {"absolute": True, "line": 100}}}})
    assert lowered.loosened(before, {**before, "rs.coverage.domain.absolute": False}) == [
        "rs.coverage.domain.absolute: turned off"
    ]
    assert lowered.loosened(before, {"rs.coverage.domain.line": 100.0}) == [
        "rs.coverage.domain.absolute: removed (was true)"
    ]
    assert lowered.loosened({"x.on": False}, {"x.on": True}) == []


def loosenings_between(old: str, new: str) -> list[str]:
    return lowered.loosened(
        lowered.flatten(tomllib.loads(old)), lowered.flatten(tomllib.loads(new))
    )


@pytest.mark.parametrize(
    ("old", "new", "message"),
    [
        ("min = 80", "min = false", "cov.min: changed from a number to a boolean"),
        ("min = 80", "min = true", "cov.min: changed from a number to a boolean"),
        ("min = true", "min = 80", "cov.min: changed from a boolean to a number"),
        ("min = false", "min = 1", "cov.min: changed from a boolean to a number"),
    ],
)
def test_a_change_between_a_number_and_a_boolean_is_a_loosening(
    old: str, new: str, message: str
) -> None:
    assert loosenings_between(f"[cov]\n{old}", f"[cov]\n{new}") == [message]


@pytest.mark.parametrize("new", ['"eighty"', "[80]"])
def test_a_number_turned_into_a_string_or_list_reads_as_removed(new: str) -> None:
    assert loosenings_between("[cov]\nmin = 80", f"[cov]\nmin = {new}") == [
        "cov.min: removed (was 80.0)"
    ]


@pytest.mark.parametrize("value", ["nan", "inf", "-inf"])
@pytest.mark.parametrize(
    ("table", "before"), [("cov", "min = 80"), ("ceilings.x", "sec = 10")], ids=["floor", "ceiling"]
)
def test_a_value_that_is_not_a_finite_number_is_a_loosening(
    table: str, before: str, value: str
) -> None:
    key = before.partition(" ")[0]
    after = f"{key} = {value}"
    assert loosenings_between(f"[{table}]\n{before}", f"[{table}]\n{after}") == [
        f"{table}.{key}: {value} is not a finite number"
    ]


ADR = """# 0007: the change ceiling rises for the settlement feature

## Decision
Relaxes: ceilings.change.lines from 1500 to 2500
- Relaxes: rs.coverage.domain.absolute from true to false
Relaxes: rs.coverage.domain.branch from 100 to removed
Relaxes: rs.coverage.domain.line from soon to later
"""


def test_a_loosening_an_adr_names_exactly_passes_and_says_which(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    base = "[ceilings.change]\nlines = 1500\n[rs.coverage.domain]\nabsolute = true\n"
    base += "line = 100\nbranch = 100\n"
    root = repository(tmp_path, {"quality/thresholds.toml": base})
    commit(root, "feat(core): second")
    branch(root)
    write(root, "quality/thresholds.toml", base.replace("1500", "2500").replace("true", "false"))
    assert lowered.main(["lowered", "--root", str(root)]) == 1
    write(root, "docs/adr/0007-wider.md", ADR)
    assert lowered.main(["lowered", "--root", str(root)]) == 0
    out = capsys.readouterr().out
    relaxed = "ceiling raised from 1500.0 to 2500.0, relaxed by docs/adr/0007-wider.md"
    assert f"ceilings.change.lines: {relaxed}" in out
    write(root, "quality/thresholds.toml", base.replace("1500", "3000"))
    assert lowered.main(["lowered", "--root", str(root)]) == 1, "the ADR names 2500, not 3000"
    write(root, "quality/thresholds.toml", base.replace("line = 100\n", ""))
    assert lowered.main(["lowered", "--root", str(root)]) == 1, "no ADR names line removed"
    write(root, "quality/thresholds.toml", base.replace("branch = 100\n", ""))
    assert lowered.main(["lowered", "--root", str(root)]) == 0, "branch removed is named"


def test_an_adr_naming_a_number_does_not_pass_a_boolean_flip(tmp_path: Path) -> None:
    root = repository(tmp_path, {"quality/thresholds.toml": "[g]\nx = true\ny = 1\n"})
    commit(root, "feat(core): second")
    branch(root)
    write(
        root,
        "docs/adr/0008-numbers.md",
        "Relaxes: g.x from 1 to 0\nRelaxes: g.y from true to false\n",
    )
    write(root, "quality/thresholds.toml", "[g]\nx = false\ny = 1\n")
    assert lowered.main(["lowered", "--root", str(root)]) == 1, "1 to 0 is not true to false"
    write(root, "quality/thresholds.toml", "[g]\nx = true\ny = 0\n")
    assert lowered.main(["lowered", "--root", str(root)]) == 1, "true to false is not 1 to 0"
    write(
        root, "docs/adr/0009-both.md", "Relaxes: g.x from true to false\nRelaxes: g.y from 1 to 0\n"
    )
    assert lowered.main(["lowered", "--root", str(root)]) == 0, "each is named in its own kind"
    write(root, "quality/thresholds.toml", "[g]\nx = false\ny = 0\n")
    assert lowered.main(["lowered", "--root", str(root)]) == 0


def test_the_change_ceiling_moves_to_its_product_keys_without_loosening(tmp_path: Path) -> None:
    old = "[ceilings.change]\nfiles = 40\nlines = 1500\n"
    root = repository(tmp_path, {"quality/thresholds.toml": old})
    commit(root, "feat(core): second")
    branch(root)

    def moved(files: int, lines: int, tests: int = 3000) -> int:
        body = f"[ceilings.change]\nproduct_files = {files}\nproduct_lines = {lines}\n"
        write(root, "quality/thresholds.toml", body + f"test_lines = {tests}\n")
        return lowered.main(["lowered", "--root", str(root)])

    assert moved(40, 1500) == 0, "the same values under the new names"
    assert moved(25, 1000) == 0, "lower is the ratchet working"
    assert moved(40, 1501) == 1, "a higher product ceiling is a raised ceiling"
    assert moved(41, 1500) == 1
    write(root, "quality/thresholds.toml", "[ceilings.change]\ntest_lines = 3000\n")
    assert lowered.main(["lowered", "--root", str(root)]) == 1, "the old keys cannot just go"


def test_parse_work_and_work_ceilings_handle_valid_and_malformed_inputs() -> None:
    sample = (
        "normal output\n"
        "ratchet-work: builds-per-check 1\n"
        "ratchet-work: tests-per-mutant 19.03\n"
        "ratchet-work: tests-per-mutant 10.51\n"
        "ratchet-work: zero 0\n"
        "ratchet-work: bad -1\n"
        "ratchet-work: bad2 nan\n"
        "ratchet-work: bad3 inf\n"
        f"ratchet-work: huge {'9' * 400}\n"
        "ratchet-work: 1bad 5\n"
        "  ratchet-work: indented 5\n"
    )
    assert budget.parse_work(sample) == {
        "builds-per-check": 1.0,
        "tests-per-mutant": 10.51,
        "zero": 0.0,
    }
    toml = (
        "[ceilings.work.mutation]\n"
        "tests-per-mutant = 12\n"
        "bad_bool = true\n"
        "bad_neg = -1\n"
        "[ceilings.work]\n"
        "not_a_table = 1\n"
    )
    assert budget.work_ceilings(toml, "mutation") == {"tests-per-mutant": 12.0}
    assert budget.work_ceilings(toml, "other") == {}
    assert budget.work_ceilings("[ceilings]\nwork = 3\n", "mutation") == {}
    assert budget.work_ceilings("[broken", "mutation") == {}
    added = budget.with_work_ceiling(
        "[ceilings.work.mutation]\nother = 1\n\n[other]\nx = 1\n",
        "mutation",
        count="tests-per-mutant",
        value=12.0,
    )
    assert budget.work_ceilings(added, "mutation") == {"other": 1.0, "tests-per-mutant": 12.0}
    assert budget.with_work_ceiling("", "mutation", count="tests-per-mutant", value=12.0) == (
        "[ceilings.work.mutation]\ntests-per-mutant = 12\n"
    )


def test_budget_timed_pipes_stdout_unchanged_and_records_work_counts(
    tmp_path: Path, capfd: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "quality").mkdir()
    script = (
        "import sys\n"
        "print('hello')\n"
        "print('ratchet-work: tests-per-mutant 10.51')\n"
        "print('err-line', file=sys.stderr)\n"
    )
    argv = [
        "budget",
        "mutation",
        "--root",
        str(tmp_path),
        "--report",
        "t.jsonl",
        "--",
        sys.executable,
        "-c",
        script,
    ]
    assert budget.main(argv) == 0
    captured = capfd.readouterr()
    assert "hello\nratchet-work: tests-per-mutant 10.51\n" in captured.out
    assert "err-line\n" in captured.err
    [rec] = [json.loads(line) for line in (tmp_path / "t.jsonl").read_text().splitlines()]
    assert rec["work"] == {"tests-per-mutant": 10.51}

    plain_argv = [
        "budget",
        "lint",
        "--root",
        str(tmp_path),
        "--report",
        "t2.jsonl",
        "--",
        sys.executable,
        "-c",
        "print('plain')",
    ]
    assert budget.main(plain_argv) == 0
    capfd.readouterr()
    [plain_rec] = [json.loads(line) for line in (tmp_path / "t2.jsonl").read_text().splitlines()]
    assert "work" not in plain_rec

    buf = io.StringIO()
    monkeypatch.setattr(sys, "stdout", buf)
    _, code = budget.timed([sys.executable, "-c", "print('via-stringio')"], tmp_path)
    assert code == 0
    assert buf.getvalue() == "via-stringio\n"


def test_work_ceilings_are_red_everywhere_including_missing_zero_over_report_and_group(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "quality").mkdir()
    (tmp_path / "quality/thresholds.toml").write_text(
        "[ceilings.work.mutation]\ntests-per-mutant = 12\n", encoding="utf-8"
    )

    class FakeMonitor:
        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        @contextlib.contextmanager
        def spawning(self) -> object:
            yield

        def register(self, _pid: int) -> None:
            pass

        def unregister(self, _pid: int) -> None:
            pass

        def result(self) -> machine.Machine:
            return machine.Machine(4, 1.0, 2.5, 2.5, 2.5, machine_read=True)

    monkeypatch.setattr(machine, "Monitor", FakeMonitor)

    def run_cmd(stdout_code: str, *extra_flags: str) -> tuple[int, str]:
        argv = [
            "budget",
            "mutation",
            "--root",
            str(tmp_path),
            *extra_flags,
            "--",
            sys.executable,
            "-c",
            stdout_code,
        ]
        return budget.main(argv), capsys.readouterr().out

    code_ok, out_ok = run_cmd("print('ratchet-work: tests-per-mutant 10.51')", "--over", "report")
    assert code_ok == 0
    assert "ratchet-budget: work mutation.tests-per-mutant was 10.51 (ceiling 12): green" in out_ok

    code_over, out_over = run_cmd(
        "print('ratchet-work: tests-per-mutant 19.03')", "--over", "report"
    )
    assert code_over == 1
    assert "ratchet-budget: work mutation.tests-per-mutant was 19.03 (ceiling 12): red" in out_over

    for snippet in ("print('done')", "print('ratchet-work: tests-per-mutant 0')"):
        code_miss, out_miss = run_cmd(snippet, "--over", "report")
        assert code_miss == 1
        assert "ratchet-budget: work mutation.tests-per-mutant missing (ceiling 12): red" in (
            out_miss
        )

    monkeypatch.undo()
    group_script = (
        "import json, os, pathlib, sys\n"
        "record = {'key': 'mutation', 'seconds': 1.0, 'status': 'unbounded', 'exit': 0,"
        " 'work': {'tests-per-mutant': 15.0}}\n"
        "manifest = {'kind': 'group', 'job': 'tier1', 'gates': ['mutation']}\n"
        "with open(sys.argv[1], 'a', encoding='utf-8') as f:\n"
        "    f.write(json.dumps(record) + '\\n')\n"
        "with open(os.environ['RATCHET_BUDGET_GROUP'], 'a', encoding='utf-8') as f:\n"
        "    f.write(json.dumps(record) + '\\n' + json.dumps(manifest) + '\\n')\n"
    )
    group_argv = [
        "budget",
        "tier1",
        "--root",
        str(tmp_path),
        "--tier",
        "tier1",
        "--over",
        "report",
        "--report",
        "group.jsonl",
        "--",
        sys.executable,
        "-c",
        group_script,
        str(tmp_path / "group.jsonl"),
    ]
    assert budget.main(group_argv) == 1
    assert "ratchet-budget: work mutation.tests-per-mutant was 15 (ceiling 12): red" in (
        capsys.readouterr().out
    )


def test_work_ceiling_set_requires_five_runs_uses_1_1_headroom_and_never_raises(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert budget.WORK_HEADROOM == 1.1
    (tmp_path / "quality").mkdir()
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.write_text("", encoding="utf-8")
    timing = tmp_path / ".ratchet/timing.jsonl"
    prior = [
        {"key": "mutation", "seconds": 1.0, "status": "unbounded", "exit": 0, "work": {"t": 10.0}}
        for _ in range(3)
    ] + [
        {"key": "mutation", "seconds": 1.0, "status": "green", "exit": 0, "work": {"t": 0.0}},
        {"key": "mutation", "seconds": 1.0, "status": "green", "exit": 1, "work": {"t": 99.0}},
        {"key": "mutation", "seconds": 1.0, "status": "red", "exit": 0, "work": {"t": 99.0}},
        {"key": "mutation", "seconds": 1.0, "status": "green", "exit": False, "work": {"t": 99.0}},
        {"kind": "tier", "key": "mutation", "status": "green", "exit": 0, "work": {"t": 99.0}},
    ]
    write_timing(timing, prior)
    assert budget.main(["budget", "mutation", "--root", str(tmp_path), "--work", "t", "--set"]) == 0
    assert "ceilings.work.mutation.t needs 5 green runs to set, has 3" in capsys.readouterr().out
    assert budget.work_ceilings(thresholds.read_text(), "mutation") == {}

    more = [
        {
            "key": "mutation",
            "seconds": 1.0,
            "status": "green",
            "exit": 0,
            "work": {"t": 99.0},
        },
        *(
            {
                "key": "mutation",
                "seconds": 1.0,
                "status": "green",
                "exit": 0,
                "work": {"t": val},
            }
            for val in (10.0, 10.5, 11.0, 10.2, 10.8, 10.0, 10.0, 10.0, 10.0, 10.0)
        ),
    ]
    write_timing(timing, more)
    assert budget.main(["budget", "mutation", "--root", str(tmp_path), "--work", "t", "--set"]) == 0
    out = capsys.readouterr().out
    assert "ceilings.work.mutation.t set to 13" in out
    assert budget.work_ceilings(thresholds.read_text(), "mutation") == {"t": 13.0}

    write_timing(
        timing,
        [
            {"key": "mutation", "seconds": 1.0, "status": "green", "exit": 0, "work": {"t": 12.5}}
            for _ in range(5)
        ],
    )
    assert budget.main(["budget", "mutation", "--root", str(tmp_path), "--work", "t", "--set"]) == 0
    assert "set to" not in capsys.readouterr().out
    assert budget.work_ceilings(thresholds.read_text(), "mutation") == {"t": 13.0}

    write_timing(
        timing,
        [
            {"key": "mutation", "seconds": 1.0, "status": "green", "exit": 0, "work": {"t": 5.0}}
            for _ in range(4)
        ],
    )
    cmd = ["--", sys.executable, "-c", "print('ratchet-work: t 5.0')"]
    assert (
        budget.main(["budget", "mutation", "--root", str(tmp_path), "--work", "t", "--set", *cmd])
        == 0
    )
    assert "ceilings.work.mutation.t set to 6" in capsys.readouterr().out
    assert budget.work_ceilings(thresholds.read_text(), "mutation") == {"t": 6.0}

    thresholds.write_text("[ceilings.work.mutation]\nt = 100\n", encoding="utf-8")
    lower_argv = [
        "budget",
        "mutation",
        "--root",
        str(tmp_path),
        "--report",
        ".ratchet/timing.jsonl",
        *cmd,
    ]
    assert budget.main(lower_argv) == 0
    assert (
        "ratchet-budget: ceilings.work.mutation.t can be lowered from 100 to 6 (6 green runs)"
        in capsys.readouterr().out
    )

    thresholds.write_text("[ceilings.work.mutation]\nt = 7\n", encoding="utf-8")
    assert budget.main(lower_argv) == 0
    assert "can be lowered" not in capsys.readouterr().out

    thresholds.write_text(
        "[ceilings.seconds]\nmutation = 0\n\n[ceilings.work.mutation]\nt = 7\n",
        encoding="utf-8",
    )
    assert budget.main([*lower_argv[:6], "--over", "report", *lower_argv[6:]]) == 0
    assert "can be lowered" not in capsys.readouterr().out


def test_budget_offers_removing_pre_tier2_seconds_ceiling_when_work_key_exists(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "quality").mkdir()
    (tmp_path / "quality/thresholds.toml").write_text(
        "[ceilings.seconds]\nmutation = 120\n\n[ceilings.work.mutation]\ntests-per-mutant = 12\n",
        encoding="utf-8",
    )
    cmd = ["--", sys.executable, "-c", "print('ratchet-work: tests-per-mutant 10')"]
    assert (
        budget.main(
            [
                "budget",
                "mutation",
                "--root",
                str(tmp_path),
                "--tier",
                "tier1",
                "--over",
                "report",
                *cmd,
            ]
        )
        == 0
    )
    tier1_out = capsys.readouterr().out
    assert "Relaxes: ceilings.seconds.mutation from 120 to removed" in tier1_out
    assert "ADR 0088" in tier1_out

    assert (
        budget.main(["budget", "mutation", "--root", str(tmp_path), "--tier", "tier2", *cmd]) == 0
    )
    assert "from 120 to removed" not in capsys.readouterr().out
