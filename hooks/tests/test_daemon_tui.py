from __future__ import annotations

import json
import subprocess
from typing import TYPE_CHECKING

import daemon
import ratchet_bin
import ratchet_run

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def test_daemon_help_and_unknown_subcommand(capsys: pytest.CaptureFixture[str]) -> None:
    assert daemon.main(["daemon.py"]) == 0
    assert "usage: daemon.py <daemon|tui>" in capsys.readouterr().out

    assert daemon.main(["daemon.py", "--help"]) == 0
    assert "Subcommands:" in capsys.readouterr().out

    assert daemon.main(["daemon.py", "bogus"]) == 2
    assert "unknown subcommand 'bogus'" in capsys.readouterr().err


def test_daemon_delegates_to_native_binary_and_handles_missing_binary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen: list[list[str]] = []

    def fake_run(cmd: list[str], *, check: bool) -> subprocess.CompletedProcess[str]:
        assert check is False
        seen.append(cmd)
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(subprocess, "run", fake_run)
    fake_bin = tmp_path / "ratchet"
    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_: fake_bin)

    assert daemon.main(["daemon.py", "daemon", "status"]) == 0
    assert seen[-1] == [str(fake_bin), "daemon", "status"]

    assert daemon.main(["daemon.py", "tui", "--once"]) == 0
    assert seen[-1] == [str(fake_bin), "tui", "--once"]

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_: None)
    assert daemon.main(["daemon.py", "daemon", "status"]) == 127
    assert "native binary unavailable" in capsys.readouterr().err


def test_offline_tui_renders_all_five_panels_text_ansi_and_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_: None)
    (tmp_path / ".ratchet").mkdir(parents=True)
    (tmp_path / "quality").mkdir(parents=True)

    (tmp_path / ".ratchet" / "timing.jsonl").write_text(
        "\n"
        "{not-json}\n"
        '{"key": ""}\n'
        '{"key": "lint", "seconds": 4.2, "status": "ok"}\n'
        '{"key": "slow", "seconds": 3.0, "status": "over", "ceiling": 2.0}\n'
        '{"key": "badnum", "seconds": "oops", "status": "ok"}\n',
        encoding="utf-8",
    )
    (tmp_path / "quality" / "thresholds.toml").write_text(
        '[ceilings.seconds]\ntier0 = 10\nslow = 2\nignored = "x"\n',
        encoding="utf-8",
    )
    (tmp_path / "ratchet.toml").write_text(
        "[project]\n"
        'name = "demo"\n'
        "schema_version = 1\n"
        "[ceilings]\n"
        "tier0_seconds = 8\n"
        "tier1_seconds = 20\n"
        "tier2_seconds = 60\n"
        "[ceilings.per_gate]\n"
        "lint = 5\n"
        "zero_cap = 0\n"
        'bad_gate = "str"\n',
        encoding="utf-8",
    )
    (tmp_path / ".ratchet" / "daemon-cache.json").write_text(
        json.dumps(
            {
                "cache_hits": 3,
                "cache_misses": 1,
                "prewarmed": 2,
                "entries": [{"gate_name": "lint"}],
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "quality" / "owed.toml").write_text(
        '[[owed]]\nrule = "comments"\npath = "scripts/x.py"\nproblem = "clean"\nsince = "0.28.0"\n',
        encoding="utf-8",
    )
    (tmp_path / ".ratchet" / "events.tsv").write_text(
        "date\tevent\tsign\tanswer\n\nshort-row\n2026-12-10\tguard\tguards/manifest.toml\tdeny\n",
        encoding="utf-8",
    )

    assert daemon.main(["daemon.py", "tui", "--once", "--no-ansi", "--repo", str(tmp_path)]) == 0
    out = capsys.readouterr().out
    assert "1. Live Gate Gantt / Timings" in out
    assert "2. Ceiling Headroom" in out
    assert "3. Cache Hit Rates" in out
    assert "4. Active Owed Items" in out
    assert "5. Live Guard Decisions" in out
    assert "WARN" in out
    assert "OVER" in out
    assert "hit_rate=75.0%" in out
    assert "guards/manifest.toml" in out

    assert daemon.main(["daemon.py", "tui", "--once", "--offline", "--repo", str(tmp_path)]) == 0
    ansi_out = capsys.readouterr().out
    assert "\x1b[1;36m" in ansi_out

    assert daemon.main(["daemon.py", "tui", "--once", "--json", "--repo", str(tmp_path)]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["cache"]["cache_entries"] == 1
    assert payload["cache"]["hit_rate"] == 0.75
    assert len(payload["owed"]) == 1
    assert len(payload["guard_decisions"]) == 1


def test_offline_tui_handles_empty_and_malformed_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_: None)
    assert daemon.main(["daemon.py", "tui", "--once", "--no-ansi", "--repo", str(tmp_path)]) == 0
    empty_out = capsys.readouterr().out
    assert "(no gate timings recorded)" in empty_out
    assert "(no ceilings configured)" in empty_out
    assert "  none" in empty_out
    assert "(no guard decisions recorded)" in empty_out

    (tmp_path / ".ratchet").mkdir(parents=True)
    (tmp_path / "quality").mkdir(parents=True)
    (tmp_path / "quality" / "thresholds.toml").write_text("= broken\n", encoding="utf-8")
    (tmp_path / "ratchet.toml").write_text('ceilings = "nope"\n', encoding="utf-8")
    (tmp_path / "quality" / "owed.toml").write_text('owed = "not-a-list"\n', encoding="utf-8")
    (tmp_path / ".ratchet" / "daemon-cache.json").write_text("{bad", encoding="utf-8")
    snap = daemon.collect_offline_snapshot(tmp_path)
    assert snap["ceilings"] == []
    assert snap["owed"] == []
    assert snap["cache"]["cache_entries"] == 0

    (tmp_path / "quality" / "thresholds.toml").write_text('ceilings = "nope"\n', encoding="utf-8")
    (tmp_path / "ratchet.toml").write_text('[ceilings]\nper_gate = "nope"\n', encoding="utf-8")
    (tmp_path / "quality" / "owed.toml").write_text("owed = [123]\n", encoding="utf-8")
    (tmp_path / ".ratchet" / "daemon-cache.json").write_text("[]", encoding="utf-8")
    snap2 = daemon.collect_offline_snapshot(tmp_path)
    assert snap2["ceilings"] == []
    assert snap2["owed"] == []
    assert snap2["cache"]["cache_entries"] == 0

    (tmp_path / "quality" / "thresholds.toml").write_text(
        '[ceilings]\nseconds = "nope"\n', encoding="utf-8"
    )
    (tmp_path / ".ratchet" / "daemon-cache.json").write_text(
        json.dumps({"cache_hits": 0, "cache_misses": 0, "entries": "not-list"}),
        encoding="utf-8",
    )
    snap3 = daemon.collect_offline_snapshot(tmp_path)
    assert snap3["cache"]["cache_entries"] == 0
    assert snap3["cache"]["hit_rate"] == 0.0


def test_ratchet_run_registers_daemon_and_tui() -> None:
    assert ratchet_run.COMMANDS["daemon"] == ("daemon.py", ("daemon",))
    assert ratchet_run.COMMANDS["tui"] == ("daemon.py", ("tui",))
    keys = list(ratchet_run.REGISTRY)
    assert keys.index("criteria-digest") < keys.index("daemon") < keys.index("documents")
    assert keys.index("triggers") < keys.index("tui") < keys.index("universe")
