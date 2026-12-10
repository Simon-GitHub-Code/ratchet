from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

import fleet
import ratchet_bin
import ratchet_run
import telemetry_sink

if TYPE_CHECKING:
    from collections.abc import Sequence

ROOT = Path(__file__).resolve().parents[2]


def _native_bin() -> Path | None:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured and Path(configured).is_file():
        return Path(configured)
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    return None


def test_telemetry_sink_records_unified_events_without_breaking_defaults(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv("RATCHET_TELEMETRY_DIR", str(tmp_path / "env-tel"))
    assert telemetry_sink.default_telemetry_dir() == tmp_path / "env-tel"
    assert fleet.default_telemetry_dir() == tmp_path / "env-tel"
    monkeypatch.delenv("RATCHET_TELEMETRY_DIR", raising=False)
    assert telemetry_sink.default_telemetry_dir() == Path.home() / ".ratchet" / "telemetry"

    out_path = telemetry_sink.record_event(
        {"kind": "flake_event", "repo": "demo", "gate": "test", "test_name": "t1"},
        telemetry_dir=tmp_path / "custom",
    )
    assert out_path == tmp_path / "custom" / "events.jsonl"
    rec = json.loads(out_path.read_text(encoding="utf-8").strip())
    assert rec["version"] == 1
    assert rec["kind"] == "flake_event"
    assert isinstance(rec["ts"], int)

    monkeypatch.setenv("RATCHET_TELEMETRY_DIR", str(tmp_path / "default-tel"))
    default_out = telemetry_sink.record_event(
        {"kind": "flake_event", "repo": "demo", "ts": 100, "gate": "test", "test_name": "t2"}
    )
    assert default_out == tmp_path / "default-tel" / "events.jsonl"

    for bad in (
        {"repo": "demo"},
        {"kind": "flake_event"},
        {"kind": "flake_event", "repo": "demo", "version": 2},
        {"kind": "flake_event", "repo": "demo", "version": True},
        {"kind": "flake_event", "repo": "demo", "ts": -5},
        {"kind": "flake_event", "repo": "demo", "ts": True},
    ):
        with pytest.raises(ValueError, match=r"telemetry event|unsupported"):
            telemetry_sink.record_event(bad, telemetry_dir=tmp_path)

    emit_code = (
        "import json, os, urllib.request\n"
        "body = {'resourceLogs': [{'resource': {'attributes': [{'key': 'service.name', "
        "'value': {'stringValue': 'api'}}]}, 'scopeLogs': [{'logRecords': [{}]}]}]}\n"
        "req = urllib.request.Request(os.environ['OTEL_EXPORTER_OTLP_ENDPOINT'] + '/v1/logs', "
        "data=json.dumps(body).encode(), headers={'Content-Type': 'application/json'})\n"
        "urllib.request.urlopen(req).close()\n"
    )
    sink_dir = tmp_path / "sink-tel"
    code = telemetry_sink.main(
        [
            "telemetry_sink.py",
            "--service",
            "api",
            "--require",
            "logs",
            "--telemetry-dir",
            str(sink_dir),
            "--",
            sys.executable,
            "-c",
            emit_code,
        ]
    )
    assert code == 0
    assert "telemetry_sink: green" in capsys.readouterr().out
    lines = (sink_dir / "events.jsonl").read_text(encoding="utf-8").splitlines()
    assert len(lines) == 1
    recorded = json.loads(lines[0])
    assert recorded["kind"] == "gate_run"
    assert recorded["gate"] == "telemetry-sink"
    assert recorded["status"] == "pass"

    monkeypatch.setenv("RATCHET_TELEMETRY_ENABLED", "1")
    monkeypatch.setenv("RATCHET_TELEMETRY_DIR", str(tmp_path / "env-enabled"))
    fail_code = telemetry_sink.main(
        [
            "telemetry_sink.py",
            "--service",
            "api",
            "--require",
            "logs",
            "--wait",
            "0.05",
            "--",
            sys.executable,
            "-c",
            "pass",
        ]
    )
    assert fail_code == 1
    env_lines = (tmp_path / "env-enabled" / "events.jsonl").read_text(encoding="utf-8").splitlines()
    assert json.loads(env_lines[0])["caught_defect"] is True


def test_parse_timestamp_and_events_cover_valid_and_invalid_inputs() -> None:
    bool_val: object = True
    assert fleet.parse_timestamp(bool_val) is None
    assert fleet.parse_timestamp(-1) is None
    assert fleet.parse_timestamp(1234) == 1234
    assert fleet.parse_timestamp(1.5) is None
    assert fleet.parse_timestamp("1700000000") == 1_700_000_000
    assert fleet.parse_timestamp("1970-01-01") == 0
    assert fleet.parse_timestamp("1970-01-01T00:01:05Z") == 65
    assert fleet.parse_timestamp("1969-12-31") is None
    assert fleet.parse_timestamp("not-a-date") is None

    valid_payloads = [
        '{"version":1,"ts":1000,"kind":"gate_run","repo":"r","branch":"main","gate":"lint","tier":"0","status":"pass","duration_s":1.2,"cache_hit":true,"caught_defect":false}',
        '{"version":null,"kind":"gate_run","repo":"r","gate":"lint","status":"fail","duration_s":2}',
        '{"ts":"2026-03-01T00:00:00Z","kind":"bite_run","repo":"r","gate":"lint","bite":"b1","passed":true}',
        '{"kind":"guard_decision","repo":"r","rule":"thresholds","action":"deny","latency_ms":null}',
        '{"kind":"merge_verdict","repo":"r","pr":42,"merge_mode":"agent","cycle_time_s":120}',
        '{"kind":"merge_verdict","repo":"r","pr":"43","merge_mode":"owner"}',
        '{"kind":"flake_event","repo":"r","gate":"test","test_name":"test_a"}',
    ]
    for raw in valid_payloads:
        parsed = fleet.parse_event(raw, default_ts=2000)
        assert parsed["version"] == 1
    assert int(str(fleet.parse_event(valid_payloads[1])["ts"])) > 0

    invalid_payloads = [
        "bad-json",
        "[]",
        '{"version":2,"kind":"flake_event","repo":"r","gate":"g","test_name":"t"}',
        '{"version":true,"kind":"flake_event","repo":"r","gate":"g","test_name":"t"}',
        '{"ts":"bad","kind":"flake_event","repo":"r","gate":"g","test_name":"t"}',
        '{"kind":"","repo":"r"}',
        '{"kind":"unknown","repo":"r"}',
        '{"kind":"gate_run","repo":"r","gate":"g","status":"pass"}',
        '{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":true}',
        '{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":-1}',
        '{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":1,"cache_hit":"yes"}',
        '{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":1,"caught_defect":1}',
        '{"kind":"bite_run","repo":"r","gate":"g","bite":"b","passed":"yes"}',
        '{"kind":"guard_decision","repo":"r","rule":"x","action":"bogus"}',
        '{"kind":"guard_decision","repo":"r","rule":"x","action":"deny","latency_ms":-1}',
        '{"kind":"merge_verdict","repo":"r","pr":1,"merge_mode":"bogus"}',
        '{"kind":"merge_verdict","repo":"r","pr":true,"merge_mode":"agent"}',
    ]
    for raw in invalid_payloads:
        with pytest.raises(fleet.TelemetryFleetError):
            fleet.parse_event(raw, default_ts=100)


def test_stats_ingestion_computation_and_formatting(tmp_path: Path) -> None:
    tel_dir = tmp_path / "telemetry"
    assert fleet.read_events(tel_dir) == []
    ev = fleet.parse_event(
        '{"ts":1000,"kind":"gate_run","repo":"alpha","gate":"slow-zero","status":"pass","duration_s":60.0,"cache_hit":false}',
        default_ts=1000,
    )
    fleet.append_event(tel_dir, ev)
    with (tel_dir / "events.jsonl").open("a", encoding="utf-8") as handle:
        handle.write("\nnot-json\n")
    assert len(fleet.read_events(tel_dir)) == 1

    repo = tmp_path / "alpha"
    (repo / ".ratchet").mkdir(parents=True)
    (repo / ".ratchet/timing.jsonl").write_text(
        "\nnot-json\n[]\n"
        '{"kind":"fault","gate":"lint","bite":"b1","seconds":1.0,"at":"2026-03-01T10:00:00Z"}\n'
        '{"kind":"fault","gate":"lint","seconds":1.0}\n'
        '{"key":"","seconds":1.0}\n'
        '{"key":"lint","seconds":2.0,"exit":1,"cache_hit":true,"at":"2026-03-01T10:05:00Z"}\n'
        '{"key":"fast","seconds":0.0,"exit":0,"at":"2026-03-01T10:06:00Z"}\n',
        encoding="utf-8",
    )
    (repo / ".ratchet/events.tsv").write_text(
        "\ndate\tevent\tsign\tstatus\n"
        "short\trow\n"
        "2026-03-01\tflake\ttest\ttest_race\n"
        "2026-03-01\tguard\tthresholds\tdeny\n"
        "2026-03-01\tmerge\t12\tagent\n"
        "2026-03-01\tdrift\thotspot:a.py\tdeclined\n",
        encoding="utf-8",
    )
    assert len(fleet.ingest_repo_local(repo, "alpha")) == 7
    assert fleet.ingest_repo_local(tmp_path / "missing", "missing") == []

    now = 1_800_000_000
    synthetic: list[dict[str, object]] = [
        {
            "version": 1,
            "ts": now - 100,
            "kind": "gate_run",
            "repo": "alpha",
            "gate": "lint",
            "status": "fail",
            "duration_s": 2.0,
            "cache_hit": True,
            "caught_defect": True,
        },
        {
            "version": 1,
            "ts": now - 90,
            "kind": "gate_run",
            "repo": "alpha",
            "gate": "slow-zero",
            "status": "pass",
            "duration_s": 60.0,
            "cache_hit": False,
            "caught_defect": False,
        },
        {
            "version": 1,
            "ts": now - 85,
            "kind": "gate_run",
            "repo": "alpha",
            "gate": "zero",
            "status": "pass",
            "duration_s": 0.0,
            "cache_hit": None,
            "caught_defect": False,
        },
        {
            "version": 1,
            "ts": now - 80,
            "kind": "bite_run",
            "repo": "alpha",
            "gate": "lint",
            "bite": "b1",
            "passed": True,
            "duration_s": 1.0,
        },
        {
            "version": 1,
            "ts": now - 70,
            "kind": "guard_decision",
            "repo": "alpha",
            "rule": "thresholds",
            "action": "deny",
            "latency_ms": 2,
        },
        {
            "version": 1,
            "ts": now - 65,
            "kind": "guard_decision",
            "repo": "alpha",
            "rule": "ok",
            "action": "allow",
            "latency_ms": 1,
        },
        {
            "version": 1,
            "ts": now - 60,
            "kind": "merge_verdict",
            "repo": "alpha",
            "pr": "1",
            "merge_mode": "agent",
            "cycle_time_s": 100.0,
        },
        {
            "version": 1,
            "ts": now - 50,
            "kind": "merge_verdict",
            "repo": "alpha",
            "pr": "2",
            "merge_mode": "owner",
            "cycle_time_s": 200.0,
        },
        {
            "version": 1,
            "ts": now - 40,
            "kind": "merge_verdict",
            "repo": "alpha",
            "pr": "3",
            "merge_mode": "wait",
            "cycle_time_s": 300.0,
        },
        {
            "version": 1,
            "ts": now - 30,
            "kind": "flake_event",
            "repo": "alpha",
            "gate": "test",
            "test_name": "t1",
        },
        {
            "version": 1,
            "ts": now - 20,
            "kind": "flake_event",
            "repo": "beta",
            "gate": "test",
            "test_name": "t2",
        },
        {
            "version": 1,
            "ts": now - 20 * 86_400,
            "kind": "flake_event",
            "repo": "alpha",
            "gate": "test",
            "test_name": "old",
        },
        {"version": 1, "ts": 0, "kind": "unknown_ignored", "repo": "alpha"},
    ]
    summary = fleet.compute_stats(synthetic, repo="alpha", since_days=7, now_ts=now)
    assert summary["autonomy_rate"] == 0.3333
    assert summary["owner_interrupts_per_week"] == 2.0
    assert summary["mean_time_to_green_s"] == 150.0
    assert summary["cache_hit_ratio"] == 0.5
    assert summary["flake_rate"] == 0.3333
    assert summary["top_guard_friction"] == [{"rule": "thresholds", "count": 1}]
    eff = summary["per_gate_efficiency"]
    assert isinstance(eff, list)
    assert eff[0]["gate"] == "slow-zero"
    assert eff[0]["prune_candidate"] is True
    assert eff[0]["p95_duration_s"] == 60.0
    assert "prune or demote" in str(eff[0]["recommendation"])
    assert "[prune-candidate:" in fleet.format_stats_text(summary)

    all_summary = fleet.compute_stats(synthetic, now_ts=now)
    assert float(str(all_summary["owner_interrupts_per_week"])) < 2.0

    empty_summary = fleet.compute_stats([], now_ts=now)
    assert empty_summary["autonomy_rate"] is None
    empty_text = fleet.format_stats_text(empty_summary)
    assert "top_guard_friction:        none" in empty_text
    assert "per_gate_efficiency:       none" in empty_text


def test_stats_bite_only_gate_efficiency() -> None:
    now = 1_800_000_000
    bite_only = fleet.compute_stats(
        [
            {
                "version": 1,
                "ts": now,
                "kind": "bite_run",
                "repo": "alpha",
                "gate": "bite-gate",
                "bite": "b1",
                "passed": True,
                "duration_s": 0.5,
            },
            {
                "version": 1,
                "ts": now,
                "kind": "bite_run",
                "repo": "alpha",
                "gate": "bite-gate",
                "bite": "b2",
                "passed": False,
                "duration_s": 0.5,
            },
        ],
        now_ts=now,
    )
    bite_eff = bite_only["per_gate_efficiency"]
    assert isinstance(bite_eff, list)
    assert bite_eff[0]["bite_catches"] == 1
    assert bite_eff[0]["runs"] == 0
    assert bite_eff[0]["p95_duration_s"] == 0.0


def test_fleet_config_paths_and_validation(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("RATCHET_FLEET_CONFIG", str(tmp_path / "f.toml"))
    monkeypatch.setenv("RATCHET_VERSIONS_DIR", str(tmp_path / "v"))
    assert fleet.default_fleet_config_path() == tmp_path / "f.toml"
    assert fleet.default_versions_dir() == tmp_path / "v"
    monkeypatch.delenv("RATCHET_FLEET_CONFIG", raising=False)
    monkeypatch.delenv("RATCHET_VERSIONS_DIR", raising=False)
    assert fleet.default_fleet_config_path() == Path.home() / ".ratchet" / "fleet.toml"
    assert fleet.default_versions_dir() == Path.home() / ".ratchet" / "versions"

    assert fleet.load_fleet_config(tmp_path / "missing.toml") == ([], [])
    cfg = tmp_path / "fleet.toml"
    cfg.write_text(
        '[local]\nroots = ["/ws/a"]\n\n'
        '[[host]]\nalias = "box1"\nroots = ["/srv"]\nratchet_bin = "/bin/ratchet"\n\n'
        '[[host]]\nname = "box2"\n',
        encoding="utf-8",
    )
    roots, hosts = fleet.load_fleet_config(cfg)
    assert roots == [Path("/ws/a")]
    assert len(hosts) == 2

    local_only_cfg = tmp_path / "local-only.toml"
    local_only_cfg.write_text('[local]\nroots = ["/ws/b"]\n', encoding="utf-8")
    assert fleet.load_fleet_config(local_only_cfg) == ([Path("/ws/b")], [])

    for bad_toml in (
        "broken = [\n",
        '[local]\nroots = "bad"\n',
        'host = "bad"\n',
        "host = [1]\n",
        '[[host]]\nroots = ["/a"]\n',
        '[[host]]\nalias = "x"\nroots = 1\n',
    ):
        bad = tmp_path / "bad.toml"
        bad.write_text(bad_toml, encoding="utf-8")
        with pytest.raises(fleet.TelemetryFleetError):
            fleet.load_fleet_config(bad)


def _setup_local_fleet_fixture(tmp_path: Path) -> tuple[Path, Path]:
    versions = tmp_path / "versions"
    (versions / "0.28.1").mkdir(parents=True)
    ws = tmp_path / "ws"
    repo_ok = ws / "alpha"
    (repo_ok / ".git").mkdir(parents=True)
    (repo_ok / ".git/HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
    (repo_ok / "ratchet.toml").write_text(
        '[project]\nname = "alpha"\nschema_version = 1\npin = "0.28.1"\n', encoding="utf-8"
    )
    repo_bad = ws / "beta-wt"
    (repo_bad / "docs/process").mkdir(parents=True)
    (repo_bad / "quality").mkdir(parents=True)
    (repo_bad / ".ratchet").mkdir(parents=True)
    wt_git = tmp_path / "wt-gitdir"
    wt_git.mkdir()
    (wt_git / "HEAD").write_text("ref: refs/heads/feat/wt\n", encoding="utf-8")
    (repo_bad / ".git").write_text(f"gitdir: {wt_git}\n", encoding="utf-8")
    (repo_bad / "docs/process/binding.md").write_text(
        "# Binding\n- Ratchet plugin:\n- Ratchet plugin: 0.27.0 at " + "a" * 40 + "\n",
        encoding="utf-8",
    )
    (repo_bad / "quality/owed.toml").write_text(
        '[[owed]]\nrule = "c"\npath = "a.py"\nproblem = "p"\nsince = "0.27.0"\n', encoding="utf-8"
    )
    (repo_bad / ".ratchet/timing.jsonl").write_text(
        "\nbad\n[]\n"
        '{"key":"","seconds":1}\n'
        '{"key":"lint","seconds":1.0,"exit":1,"status":"failed"}\n'
        '{"key":"slow","seconds":35.0,"exit":0,"status":"over","ceiling":10.0}\n',
        encoding="utf-8",
    )
    (repo_bad / ".ratchet/drain.lock").write_text("1\n", encoding="utf-8")
    (repo_bad / ".ratchet/note.txt").write_text("x\n", encoding="utf-8")

    repo_broken = ws / "gamma"
    (repo_broken / "guards").mkdir(parents=True)
    (repo_broken / "docs/process").mkdir(parents=True)
    (repo_broken / "quality").mkdir(parents=True)
    (repo_broken / "guards/manifest.toml").write_text("", encoding="utf-8")
    (repo_broken / "docs/process/binding.md").write_text("# Binding\n", encoding="utf-8")
    (repo_broken / "ratchet.toml").write_text("broken = [\n", encoding="utf-8")
    (repo_broken / "quality/owed.toml").write_text("broken = [\n", encoding="utf-8")
    (repo_broken / ".git").write_text("not-a-gitdir\n", encoding="utf-8")

    repo_minimal = ws / "delta"
    repo_minimal.mkdir(parents=True)
    (repo_minimal / "ratchet.toml").write_text("[project]\nschema_version = 1\n", encoding="utf-8")
    (ws / "target/nested").mkdir(parents=True)
    (ws / "a/b/c/d/too-deep").mkdir(parents=True)
    (ws / "a/b/c/d/too-deep/ratchet.toml").write_text('[project]\nname = "d"\n', encoding="utf-8")
    return ws, versions


def test_fleet_local_scan_zero_egress_and_ssh_fault_isolation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ws, versions = _setup_local_fleet_fixture(tmp_path)
    ssh_calls: list[list[str]] = []

    def recording_ssh(cmd: list[str]) -> tuple[int, str, str]:
        ssh_calls.append(cmd)
        responses = {
            "good-box": (
                0,
                json.dumps(
                    {
                        "local_repos": [
                            {
                                "name": "remote-app",
                                "path": "/srv/remote-app",
                                "branch": "main",
                                "pinned_version": "0.28.1",
                                "healthy": True,
                            }
                        ]
                    }
                ),
                "",
            ),
            "empty-box": (0, '{"repos":[]}', ""),
            "dead-box": (255, "", "connect timed out"),
            "bad-json-box": (0, "not-json", ""),
            "missing-key-box": (0, "{}", ""),
        }
        return responses.get(cmd[5], (255, "", ""))

    local_only = fleet.scan_fleet(
        [ws, tmp_path / "missing"],
        [],
        versions_dir=versions,
        installed_version="0.28.1",
        runner=recording_ssh,
    )
    assert ssh_calls == []
    assert local_only["total_repos"] == 4
    assert local_only["unhealthy_repos"] == 1
    assert "pin-drift broken-pin-cache owed=1 failed=lint slow=slow locks=drain.lock" in (
        fleet.format_fleet_text(local_only)
    )

    remote_report = fleet.scan_fleet(
        [],
        [
            {"alias": "good-box", "roots": ["/srv"], "ratchet_bin": None},
            {"alias": "empty-box", "roots": [], "ratchet_bin": "/opt/ratchet"},
            {"alias": "dead-box", "roots": [], "ratchet_bin": None},
            {"alias": "silent-box", "roots": [], "ratchet_bin": None},
            {"alias": "bad-json-box", "roots": [], "ratchet_bin": None},
            {"alias": "missing-key-box", "roots": [], "ratchet_bin": None},
        ],
        versions_dir=versions,
        installed_version="0.28.1",
        runner=recording_ssh,
    )
    assert len(ssh_calls) == 6
    assert ssh_calls[0][:5] == ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5"]
    assert remote_report["total_repos"] == 1
    assert remote_report["unreachable_hosts"] == 4
    remote_text = fleet.format_fleet_text(remote_report)
    assert "local: no adopted repositories found" in remote_text
    assert "host=good-box repo=remote-app" in remote_text
    assert "host=empty-box no adopted repositories" in remote_text
    assert "[ERR] host=dead-box error=connect timed out" in remote_text

    def fake_subproc_ok(cmd: Sequence[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout='{"local_repos":[]}', stderr="")

    monkeypatch.setattr(subprocess, "run", fake_subproc_ok)
    assert fleet.scan_remote_host({"alias": "ok"})["reachable"] is True

    def fake_subproc_err(
        _cmd: Sequence[str], **_kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        msg = "ssh missing"
        raise OSError(msg)

    monkeypatch.setattr(subprocess, "run", fake_subproc_err)
    assert fleet.scan_remote_host({"alias": "err"})["reachable"] is False


def test_fleet_cli_offline_stats_and_fleet(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    tel = tmp_path / "tel"
    ev = '{"kind":"merge_verdict","repo":"demo","pr":7,"merge_mode":"agent","cycle_time_s":60}'
    assert (
        fleet.main(["fleet.py", "stats", "--offline", "--dir", str(tel), "--record-json", ev]) == 0
    )
    assert "recorded merge_verdict event" in capsys.readouterr().out
    assert (
        fleet.main(
            ["fleet.py", "stats", "--offline", "--dir", str(tel), "--record-json", ev, "--json"]
        )
        == 0
    )
    assert '"merge_mode":"agent"' in capsys.readouterr().out
    assert fleet.main(["fleet.py", "stats", "--offline", "--dir", str(tel), "--repo", "demo"]) == 0
    assert "autonomy_rate:             100.0%" in capsys.readouterr().out
    assert fleet.main(["fleet.py", "stats", "--offline", "--dir", str(tel), "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["agent_merges"] == 2
    assert (
        fleet.main(["fleet.py", "stats", "--offline", "--dir", str(tel), "--record-json", "bad"])
        == 1
    )
    assert "fleet:" in capsys.readouterr().err

    repo = tmp_path / "ws/app"
    repo.mkdir(parents=True)
    ver = ratchet_bin.plugin_version()
    (repo / "ratchet.toml").write_text(
        f'[project]\nname = "app"\nschema_version = 1\npin = "{ver}"\n', encoding="utf-8"
    )
    versions = tmp_path / "versions"
    (versions / ver).mkdir(parents=True)
    cfg = tmp_path / "fleet.toml"
    cfg.write_text('[[host]]\nalias = "box1"\n', encoding="utf-8")

    def fake_runner(_cmd: list[str]) -> tuple[int, str, str]:
        return 0, '{"local_repos":[]}', ""

    assert (
        fleet.main(
            [
                "fleet.py",
                "fleet",
                "--offline",
                "--root",
                str(tmp_path / "ws"),
                "--host",
                "box1",
                "--host",
                "box2",
                "--versions-dir",
                str(versions),
                "--config",
                str(cfg),
                "--json",
            ],
            runner=fake_runner,
        )
        == 0
    )
    fleet_out = json.loads(capsys.readouterr().out)
    assert fleet_out["total_repos"] == 1
    assert len(fleet_out["remote_hosts"]) == 2
    assert (
        fleet.main(
            [
                "fleet.py",
                "fleet",
                "--offline",
                "--root",
                str(tmp_path / "ws"),
                "--versions-dir",
                str(versions),
                "--config",
                str(tmp_path / "no-cfg.toml"),
            ]
        )
        == 0
    )
    assert "repo=app" in capsys.readouterr().out


def test_fleet_delegation_ratchet_run_and_native_parity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    tel = tmp_path / "tel"
    ev = '{"kind":"merge_verdict","repo":"demo","pr":7,"merge_mode":"agent","cycle_time_s":60}'
    assert (
        fleet.main(["fleet.py", "stats", "--offline", "--dir", str(tel), "--record-json", ev]) == 0
    )
    capsys.readouterr()

    assert "stats" in ratchet_run.COMMANDS
    assert "fleet" in ratchet_run.COMMANDS
    assert ratchet_run.resolve_command("stats", ["--json"]) is not None
    assert ratchet_run.resolve_command("fleet", ["--json"]) is not None

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    monkeypatch.setattr(sys, "argv", ["fleet.py", "stats", "--dir", str(tel), "--json"])
    assert fleet.main() == 0
    assert '"agent_merges":1' in capsys.readouterr().out

    def fake_native_run(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="native-ok\n", stderr="native-w\n")

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: Path("/fake/ratchet"))
    monkeypatch.setattr(subprocess, "run", fake_native_run)
    assert fleet.main(["fleet.py", "stats", "--json"]) == 0
    captured = capsys.readouterr()
    assert captured.out == "native-ok\n"
    assert captured.err == "native-w\n"

    def fake_native_quiet(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="", stderr="")

    monkeypatch.setattr(subprocess, "run", fake_native_quiet)
    assert fleet.main(["fleet.py", "fleet"]) == 0

    monkeypatch.undo()
    native = _native_bin()
    if native is not None:
        proc_stats = subprocess.run(  # noqa: S603
            [str(native), "stats", "--dir", str(tel), "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        assert json.loads(proc_stats.stdout)["agent_merges"] == 1
        repo = tmp_path / "ws/app"
        repo.mkdir(parents=True)
        ver = ratchet_bin.plugin_version()
        (repo / "ratchet.toml").write_text(
            f'[project]\nname = "app"\nschema_version = 1\npin = "{ver}"\n', encoding="utf-8"
        )
        versions = tmp_path / "versions"
        (versions / ver).mkdir(parents=True)
        proc_fleet = subprocess.run(  # noqa: S603
            [
                str(native),
                "fleet",
                "--root",
                str(tmp_path / "ws"),
                "--versions-dir",
                str(versions),
                "--config",
                str(tmp_path / "no-cfg.toml"),
                "--json",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        native_fleet = json.loads(proc_fleet.stdout)
        assert native_fleet["total_repos"] == 1
        assert native_fleet["local_repos"][0]["name"] == "app"


def test_formal_telemetry_events_and_cache_ingestion(tmp_path: Path) -> None:
    ev_pass = fleet.parse_event(
        json.dumps(
            {
                "kind": "formal_run",
                "repo": "alpha",
                "model": "mutex",
                "backend": "state-machine-spec",
                "passed": True,
                "states_explored": 14,
                "cached": True,
                "duration_s": 0.25,
            }
        ),
        default_ts=100,
    )
    ev_fail = fleet.parse_event(
        json.dumps(
            {
                "kind": "formal_run",
                "repo": "alpha",
                "model": "lock",
                "passed": False,
                "states_explored": None,
                "cached": None,
            }
        ),
        default_ts=101,
    )
    for bad in (
        {"kind": "formal_run", "repo": "a", "model": "m", "passed": "yes"},
        {"kind": "formal_run", "repo": "a", "model": "m", "passed": True, "states_explored": -1},
        {"kind": "formal_run", "repo": "a", "model": "m", "passed": True, "states_explored": True},
        {"kind": "formal_run", "repo": "a", "model": "m", "passed": True, "cached": "yes"},
    ):
        with pytest.raises(fleet.TelemetryFleetError):
            fleet.parse_event(json.dumps(bad), default_ts=100)

    repo = tmp_path / "repo"
    (repo / ".ratchet").mkdir(parents=True)
    cache_path = repo / ".ratchet/formal-cache.json"
    cache_path.write_text(
        json.dumps(
            {
                "version": 1,
                "entries": {
                    "k1": {
                        "name": "cache_model",
                        "backend": "state-machine-spec",
                        "passed": True,
                        "states_explored": 8,
                    },
                    "k2": "not-a-dict",
                    "k3": {"name": "", "passed": False},
                    "k4": {"name": "bad_states", "passed": False, "states_explored": "bad"},
                },
            }
        ),
        encoding="utf-8",
    )
    local_events = fleet.ingest_repo_local(repo, "alpha")
    stats = fleet.compute_stats([ev_pass, ev_fail, *local_events], repo="alpha", now_ts=200)
    assert stats["formal_models_total"] == 4
    assert stats["formal_models_passing"] == 2
    assert stats["formal_states_explored"] == 22
    assert stats["formal_cached_runs"] == 3
    text = fleet.format_stats_text(stats)
    assert "formal_coverage:" in text
    assert "2/4 models passing" in text

    cache_path.write_text("{bad", encoding="utf-8")
    assert fleet.ingest_repo_local(repo, "alpha") == []
    cache_path.write_text("{}", encoding="utf-8")
    assert fleet.ingest_repo_local(repo, "alpha") == []
    assert (
        fleet.compute_stats(
            [
                {
                    "kind": "formal_run",
                    "repo": "alpha",
                    "model": "m",
                    "passed": True,
                    "states_explored": "bad",
                    "cached": False,
                }
            ],
            repo="alpha",
            now_ts=200,
        )["formal_states_explored"]
        == 0
    )
