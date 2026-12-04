from __future__ import annotations

import os
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

import with_pgroup


def _pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def test_run_in_group_passes_through_exit_codes_and_handles_missing_command() -> None:
    assert (
        with_pgroup.main(["with_pgroup.py", "--", sys.executable, "-c", "raise SystemExit(0)"]) == 0
    )
    assert (
        with_pgroup.main(["with_pgroup.py", "--", sys.executable, "-c", "raise SystemExit(7)"]) == 7
    )
    assert (
        with_pgroup.run_in_group(["definitely-no-such-ratchet-binary-xyz"])
        == with_pgroup.NOT_FOUND_EXIT
    )
    with pytest.raises(SystemExit):
        with_pgroup.parse_args(["with_pgroup.py", "--"])
    assert with_pgroup.parse_args(["with_pgroup.py", "echo", "hi"]).command == ["echo", "hi"]


def test_run_in_group_kills_sigterm_ignoring_grandchild_on_parent_exit(tmp_path: Path) -> None:
    pid_file = tmp_path / "grandchild.pid"
    child_code = (
        "import os, pathlib, signal, time; "
        "signal.signal(signal.SIGTERM, signal.SIG_IGN); "
        f"pathlib.Path({str(pid_file)!r}).write_text(str(os.getpid()), encoding='utf-8'); "
        "time.sleep(60)"
    )
    launcher = (
        "import pathlib, subprocess, sys, time\n"
        f"pid_file = pathlib.Path({str(pid_file)!r})\n"
        f"subprocess.Popen([sys.executable, '-c', {child_code!r}])\n"
        "deadline = time.monotonic() + 5.0\n"
        "while not pid_file.is_file() and time.monotonic() < deadline:\n"
        "    time.sleep(0.01)\n"
    )
    code = with_pgroup.run_in_group(
        [sys.executable, "-c", launcher],
        kill_after=0.08,
    )
    assert code == 0
    grandchild_pid = int(pid_file.read_text(encoding="utf-8").strip())
    deadline = time.monotonic() + 2.0
    while _pid_alive(grandchild_pid) and time.monotonic() < deadline:
        time.sleep(0.02)
    assert not _pid_alive(grandchild_pid)


def test_run_in_group_enforces_timeout_and_reaps_children(tmp_path: Path) -> None:
    pid_file = tmp_path / "slow.pid"
    code = with_pgroup.main(
        [
            "with_pgroup.py",
            "--timeout",
            "0.4",
            "--kill-after",
            "0.05",
            "--",
            "/bin/sh",
            "-c",
            f"echo $$ > {pid_file}; exec sleep 60",
        ]
    )
    assert code == with_pgroup.TIMEOUT_EXIT
    pid = int(pid_file.read_text(encoding="utf-8").strip())
    assert not _pid_alive(pid)


def test_run_in_group_forwards_sigterm_to_process_group(tmp_path: Path) -> None:
    ready = tmp_path / "ready"
    script = Path(__file__).resolve().parents[2] / "scripts/with_pgroup.py"
    child_code = (
        "import pathlib, time\n"
        f"pathlib.Path({str(ready)!r}).write_text('ok', encoding='utf-8')\n"
        "time.sleep(60)\n"
    )
    wrapper = subprocess.Popen(  # noqa: S603 # -- plugin's own script with fixed argv
        [
            sys.executable,
            str(script),
            "--kill-after",
            "0.05",
            "--",
            sys.executable,
            "-c",
            child_code,
        ]
    )
    deadline = time.monotonic() + 5.0
    while not ready.is_file() and time.monotonic() < deadline:
        time.sleep(0.02)
    assert ready.is_file()
    wrapper.send_signal(signal.SIGTERM)
    assert wrapper.wait(timeout=5.0) == 128 + signal.SIGTERM


def test_terminate_group_skips_when_already_gone_and_exits_early_on_term() -> None:
    with_pgroup.terminate_group(999_999_999, kill_after=0.05)

    proc = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"],
        start_new_session=True,
    )
    start = time.monotonic()
    with_pgroup.terminate_group(proc.pid, kill_after=5.0, proc=proc)
    proc.wait(timeout=5.0)
    assert time.monotonic() - start < 3.0


def test_run_in_group_signal_handler_in_process() -> None:
    script = "import os, signal, time\nos.kill(os.getppid(), signal.SIGTERM)\ntime.sleep(5)\n"
    code = with_pgroup.run_in_group([sys.executable, "-c", script], kill_after=0.1)
    assert code == 128 + signal.SIGTERM
