#!/usr/bin/env python3
from __future__ import annotations

import argparse
import contextlib
import os
import signal
import subprocess
import sys
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from types import FrameType

DEFAULT_KILL_AFTER = 5.0
TIMEOUT_EXIT = 124
NOT_FOUND_EXIT = 127
POLL_INTERVAL = 0.02


def group_alive(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    return True


def terminate_group(
    pgid: int,
    kill_after: float,
    proc: subprocess.Popen[bytes] | None = None,
) -> None:
    def _alive() -> bool:
        if proc is not None:
            proc.poll()
        return group_alive(pgid)

    if not _alive():
        return
    with contextlib.suppress(ProcessLookupError):
        os.killpg(pgid, signal.SIGTERM)
    deadline = time.monotonic() + max(0.0, kill_after)
    while time.monotonic() < deadline:
        if not _alive():
            return
        time.sleep(POLL_INTERVAL)
    with contextlib.suppress(ProcessLookupError):
        os.killpg(pgid, signal.SIGKILL)


def run_in_group(
    command: list[str],
    *,
    timeout: float | None = None,
    kill_after: float = DEFAULT_KILL_AFTER,
) -> int:
    try:
        proc = subprocess.Popen(command, start_new_session=True)
    except FileNotFoundError:
        print(f"with_pgroup: command not found: {command[0]}", file=sys.stderr)
        return NOT_FOUND_EXIT

    pgid = proc.pid
    caught: list[int] = []

    def _on_signal(signum: int, _frame: FrameType | None) -> None:
        caught.append(signum)
        with contextlib.suppress(ProcessLookupError):
            os.killpg(pgid, signum)

    prev_term = signal.signal(signal.SIGTERM, _on_signal)
    prev_int = signal.signal(signal.SIGINT, _on_signal)
    timed_out = False
    try:
        try:
            code = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            code = TIMEOUT_EXIT
    finally:
        terminate_group(pgid, kill_after, proc=proc)
        proc.wait()
        signal.signal(signal.SIGTERM, prev_term)
        signal.signal(signal.SIGINT, prev_int)

    if timed_out:
        return TIMEOUT_EXIT
    if caught:
        return 128 + caught[-1]
    return code


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="with_pgroup.py",
        description="Run a command in an isolated process group and kill all descendants on exit.",
    )
    parser.add_argument("--timeout", type=float, default=None)
    parser.add_argument("--kill-after", type=float, default=DEFAULT_KILL_AFTER)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    options = parser.parse_args(argv[1:])
    cmd = list(options.command)
    if cmd and cmd[0] == "--":
        cmd = cmd[1:]
    if not cmd:
        parser.error("missing command after `--`")
    options.command = cmd
    return options


def main(argv: list[str]) -> int:
    options = parse_args(argv)
    return run_in_group(
        options.command,
        timeout=options.timeout,
        kill_after=options.kill_after,
    )


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
