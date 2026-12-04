from __future__ import annotations

import subprocess
from typing import TYPE_CHECKING

import ratchet_run

if TYPE_CHECKING:
    import pytest


def test_ratchet_run_help_list_and_unknown(capsys: pytest.CaptureFixture[str]) -> None:
    assert ratchet_run.main(["ratchet_run.py"]) == 0
    assert "Available commands:" in capsys.readouterr().out

    assert ratchet_run.main(["ratchet_run.py", "--help"]) == 0
    assert "usage: ratchet_run.py" in capsys.readouterr().out

    assert ratchet_run.main(["ratchet_run.py", "--list"]) == 0
    listed = set(capsys.readouterr().out.splitlines())
    assert {"conformance", "guard-diff", "merge-ready", "plugin-pin", "with-pgroup"} <= listed

    assert ratchet_run.main(["ratchet_run.py", "no-such-cmd"]) == 2
    assert "unknown command 'no-such-cmd'" in capsys.readouterr().err


def test_ratchet_run_dispatches_commands_and_guard_diff(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[list[str]] = []

    def fake_run(
        cmd: list[str], *, env: dict[str, str], check: bool
    ) -> subprocess.CompletedProcess[str]:
        assert check is False
        assert env["RATCHET_PLUGIN_DIR"] == str(ratchet_run.PLUGIN_ROOT)
        seen.append(cmd)
        return subprocess.CompletedProcess(cmd, 1)

    monkeypatch.setattr(subprocess, "run", fake_run)

    assert ratchet_run.main(["ratchet_run.py", "settings-check", "--root", "/repo"]) == 1
    assert seen[-1][-3:] == ["--check", "--root", "/repo"]
    assert seen[-1][3].endswith("scripts/settings_rules.py")

    assert ratchet_run.main(["ratchet_run.py", "guard-diff"]) == 0
    assert "ratchet_guards" in seen[-1][3]

    assert ratchet_run.main(["ratchet_run.py", "guard-diff", "--strict"]) == 1
    assert "--strict" in seen[-1]
