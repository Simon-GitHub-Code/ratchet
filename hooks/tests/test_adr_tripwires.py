import json
import sys
from pathlib import Path

import pytest

import adr_tripwires
import runrecord


def _write_jsonl(path: Path, records: list[dict[str, object]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(item) + "\n" for item in records), encoding="utf-8")


def test_frontmatter_and_scalar_parsing_handles_all_supported_yaml_constructs() -> None:
    assert adr_tripwires.extract_frontmatter("no frontmatter") is None
    assert adr_tripwires.extract_frontmatter("---\nunclosed: true\n") is None
    assert adr_tripwires.parse_frontmatter("plain markdown") == {}

    doc = (
        "---\n"
        "# comment line\n"
        "  orphan_indented: ignored\n"
        "not_a_pair\n"
        "status: accepted\n"
        "empty_section:\n"
        "bool_t: true\n"
        "bool_f: false\n"
        "nothing: null\n"
        "tilde: ~\n"
        "count: -42\n"
        "ratio: 1.5e-1\n"
        'quoted_json: "hello\\nworld"\n'
        'quoted_bad: "bad\\q"\n'
        "single_quoted: 'plain'\n"
        'json_list: ["a", "b"]\n'
        "fallback_list: [alpha, , 3, true]\n"
        "empty_str: \n"
        "tripwire:\n"
        "  not_a_kv\n"
        "  kind: command\n"
        "  command:\n"
        "    - python3\n"
        "    - -c\n"
        "    - print(1)\n"
        "  expect_exit: 0\n"
        "tripwires:\n"
        "  - plain_scalar\n"
        "  -\n"
        "    kind: telemetry\n"
        "    metric: latency\n"
        "  -\n"
        "  - kind: telemetry\n"
        "    metric: errors\n"
        "---\n# Body\n"
    )
    meta = adr_tripwires.parse_frontmatter(doc)
    assert meta["status"] == "accepted"
    assert meta["empty_section"] == {}
    assert meta["bool_t"] is True
    assert meta["bool_f"] is False
    assert meta["nothing"] is None
    assert meta["tilde"] is None
    assert meta["count"] == -42
    assert meta["ratio"] == pytest.approx(0.15)
    assert meta["quoted_json"] == "hello\nworld"
    assert meta["quoted_bad"] == "bad\\q"
    assert meta["single_quoted"] == "plain"
    assert meta["json_list"] == ["a", "b"]
    assert meta["fallback_list"] == ["alpha", 3, True]
    assert meta["empty_str"] == {}
    assert meta["tripwire"] == {
        "kind": "command",
        "command": ["python3", "-c", "print(1)"],
        "expect_exit": 0,
    }
    assert meta["tripwires"] == [
        "plain_scalar",
        {"kind": "telemetry", "metric": "latency"},
        {"kind": "telemetry", "metric": "errors"},
    ]
    assert adr_tripwires._parse_scalar("   ") == ""  # noqa: SLF001 # -- direct scalar edge check


def test_parse_tripwire_validates_telemetry_command_and_error_cases() -> None:
    bad_shape = adr_tripwires.parse_tripwire("docs/adr/0001.md", "not-a-map")
    assert isinstance(bad_shape, adr_tripwires.Evaluation)
    assert bad_shape.status == "error"

    bad_kind = adr_tripwires.parse_tripwire("docs/adr/0001.md", {"kind": "other"})
    assert isinstance(bad_kind, adr_tripwires.Evaluation)
    assert "unsupported kind" in bad_kind.detail

    telemetry_errors = [
        {"kind": "telemetry", "metric": "", "op": ">", "threshold": 1},
        {"kind": "telemetry", "metric": "m", "op": "==", "threshold": 1},
        {"kind": "telemetry", "metric": "m", "op": ">", "threshold": True},
        {"kind": "telemetry", "metric": "m", "op": ">", "threshold": 1, "gate": "  "},
        {"kind": "telemetry", "metric": "m", "op": ">", "threshold": 1, "window_runs": 0},
        {"kind": "telemetry", "metric": "m", "op": ">", "threshold": 1, "window_runs": True},
    ]
    for raw in telemetry_errors:
        result = adr_tripwires.parse_tripwire("docs/adr/0001.md", raw)
        assert isinstance(result, adr_tripwires.Evaluation), raw
        assert result.status == "error"

    ok_tel = adr_tripwires.parse_tripwire(
        "docs/adr/0001.md",
        {
            "kind": "telemetry",
            "metric": " gate_p95_seconds ",
            "gate": " test ",
            "op": ">=",
            "threshold": 5,
            "window_runs": 10,
            "message": None,
        },
    )
    assert ok_tel == adr_tripwires.Tripwire(
        adr_path="docs/adr/0001.md",
        kind="telemetry",
        metric="gate_p95_seconds",
        gate="test",
        op=">=",
        threshold=5.0,
        window_runs=10,
        message="",
    )

    command_errors = [
        {"kind": "command", "command": []},
        {"kind": "command", "command": "echo hi"},
        {"kind": "command", "command": ["echo", ""]},
        {"kind": "command", "command": ["echo"], "expect_exit": True},
        {"kind": "command", "command": ["echo"], "timeout": 0},
        {"kind": "command", "command": ["echo"], "timeout": "fast"},
    ]
    for raw in command_errors:
        result = adr_tripwires.parse_tripwire("docs/adr/0001.md", raw)
        assert isinstance(result, adr_tripwires.Evaluation), raw
        assert result.status == "error"

    ok_cmd = adr_tripwires.parse_tripwire(
        "docs/adr/0001.md",
        {
            "kind": "command",
            "command": ["python3", "-c", "pass"],
            "expect_exit": 0,
            "timeout": 5,
            "message": "check invariant",
        },
    )
    assert ok_cmd == adr_tripwires.Tripwire(
        adr_path="docs/adr/0001.md",
        kind="command",
        command=("python3", "-c", "pass"),
        expect_exit=0,
        timeout=5.0,
        message="check invariant",
    )


def test_load_adr_tripwires_skips_inactive_symlinks_and_unreadable_files(tmp_path: Path) -> None:
    assert adr_tripwires.load_adr_tripwires(tmp_path) == []
    assert adr_tripwires.evaluate_repo(tmp_path) == []

    adr_dir = tmp_path / "docs/adr"
    adr_dir.mkdir(parents=True)
    (adr_dir / "0001-plain.md").write_text(
        "---\nstatus: accepted\n---\n# Plain\n", encoding="utf-8"
    )
    (adr_dir / "0002-superseded.md").write_text(
        "---\nstatus: superseded by 0003\ntripwire:\n  kind: telemetry\n  metric: x\n"
        '  op: ">"\n  threshold: 1\n---\n# Old\n',
        encoding="utf-8",
    )
    (adr_dir / "0003-binary.md").write_bytes(b"\xff\xfe\x00")
    target = tmp_path / "outside.md"
    target.write_text("---\nstatus: accepted\n---\n# Link\n", encoding="utf-8")
    (adr_dir / "0004-link.md").symlink_to(target)
    (adr_dir / "0005-bad-list.md").write_text(
        "---\nstatus: accepted\ntripwires: not-a-list\n---\n# Bad list\n",
        encoding="utf-8",
    )
    (adr_dir / "0006-good.md").write_text(
        "---\nstatus: accepted\ntripwire:\n  kind: telemetry\n  metric: custom\n"
        '  op: ">"\n  threshold: 2\n---\n# Good\n',
        encoding="utf-8",
    )
    loaded = adr_tripwires.load_adr_tripwires(tmp_path)
    assert len(loaded) == 2
    assert isinstance(loaded[0], adr_tripwires.Evaluation)
    assert loaded[0].adr_path == "docs/adr/0005-bad-list.md"
    assert isinstance(loaded[1], adr_tripwires.Tripwire)
    assert loaded[1].adr_path == "docs/adr/0006-good.md"


def test_telemetry_metrics_compute_duration_p95_flake_denial_and_generic_values(
    tmp_path: Path,
) -> None:
    timing = tmp_path / runrecord.TIMING
    telemetry = tmp_path / adr_tripwires.TELEMETRY_LOG
    _write_jsonl(
        timing,
        [
            {"kind": "tier", "key": "tier0", "seconds": 99.0, "exit": 0},
            {"key": "lint", "seconds": 1.0, "exit": 0, "tree": "t1"},
            {"key": "test", "seconds": 2.0, "exit": 0, "tree": "t1"},
            {"key": "test", "seconds": 4.0, "exit": 1, "tree": "t1"},
            {"key": "test", "seconds": 10.0, "exit": 0, "tree": "t2"},
            {"key": "test", "seconds": "bad", "exit": True, "tree": runrecord.NO_TREE},
        ],
    )
    _write_jsonl(
        telemetry,
        [
            {"kind": "guard", "gate": "edit", "decision": "allow"},
            {"kind": "guard", "gate": "edit", "decision": "denied"},
            {"decision": "deny", "gate": "bash"},
            {"metric": "queue_depth", "value": 7, "gate": "drain"},
            {"metric": "queue_depth", "value": 12, "gate": "drain"},
            {"custom_metric": 3.5},
            {"custom_metric": "ignore"},
        ],
    )
    records = adr_tripwires.load_telemetry_records(tmp_path)
    assert (
        adr_tripwires.compute_metric(records, metric="gate_duration_seconds", gate="test") == 10.0
    )
    assert (
        adr_tripwires.compute_metric(
            records, metric="gate_duration_seconds", gate="test", window_runs=2
        )
        == 10.0
    )
    assert adr_tripwires.compute_metric(records, metric="gate_p95_seconds", gate="test") == 10.0
    assert adr_tripwires.compute_metric(records, metric="gate_p95_seconds", gate="missing") is None
    assert adr_tripwires.compute_metric(records, metric="flake_rate", gate="test") == pytest.approx(
        0.5
    )
    assert (
        adr_tripwires.compute_metric(records, metric="flake_rate", gate="test", window_runs=1)
        == 0.0
    )
    assert adr_tripwires.compute_metric(records, metric="flake_rate", gate="missing") is None
    assert adr_tripwires.compute_metric(records, metric="guard_denial_rate") == pytest.approx(2 / 3)
    assert (
        adr_tripwires.compute_metric(
            records, metric="guard_denial_rate", gate="edit", window_runs=1
        )
        == 1.0
    )
    assert adr_tripwires.compute_metric(records, metric="guard_denial_rate", gate="missing") is None
    assert (
        adr_tripwires.compute_metric([{"guard_denial_rate": 0.25}], metric="guard_denial_rate")
        == 0.25
    )
    assert (
        adr_tripwires.compute_metric(records, metric="queue_depth", gate="drain", window_runs=1)
        == 12.0
    )
    assert adr_tripwires.compute_metric(records, metric="custom_metric") == 3.5

    explicit = adr_tripwires.load_telemetry_records(tmp_path, paths=(telemetry,))
    assert len(explicit) == 7


def test_evaluate_telemetry_and_command_tripwires_cover_all_outcomes(tmp_path: Path) -> None:
    tel = adr_tripwires.Tripwire(
        adr_path="docs/adr/0001.md",
        kind="telemetry",
        metric="gate_duration_seconds",
        gate="test",
        op=">",
        threshold=5.0,
        message="too slow",
    )
    no_data = adr_tripwires.evaluate_telemetry(tel, [])
    assert no_data.status == "no_data"
    assert "gate_duration_seconds[test]: no telemetry data yet" in no_data.detail

    ok_eval = adr_tripwires.evaluate_telemetry(tel, [{"key": "test", "seconds": 2.0}])
    assert ok_eval.status == "ok"
    assert "(not > 5) (too slow)" in ok_eval.detail

    tel_no_msg = adr_tripwires.Tripwire(
        adr_path="docs/adr/0001.md",
        kind="telemetry",
        metric="custom",
        op="<=",
        threshold=3.0,
    )
    tripped = adr_tripwires.evaluate_telemetry(tel_no_msg, [{"custom": 2.0}])
    assert tripped.status == "tripped"
    assert tripped.as_dict()["status"] == "tripped"

    cmd_ok = adr_tripwires.Tripwire(
        adr_path="docs/adr/0002.md",
        kind="command",
        command=(sys.executable, "-c", "import sys; sys.exit(0)"),
        expect_exit=0,
        timeout=5.0,
        message="must pass",
    )
    assert adr_tripwires.evaluate_command(cmd_ok, tmp_path, run_commands=False).status == "skipped"
    assert adr_tripwires.evaluate_command(cmd_ok, tmp_path, run_commands=True).status == "ok"

    cmd_fail = adr_tripwires.Tripwire(
        adr_path="docs/adr/0002.md",
        kind="command",
        command=(sys.executable, "-c", "import sys; sys.exit(3)"),
        expect_exit=0,
        timeout=5.0,
    )
    failed = adr_tripwires.evaluate_command(cmd_fail, tmp_path, run_commands=True)
    assert failed.status == "tripped"
    assert "exited 3 (expected 0)" in failed.detail

    cmd_timeout = adr_tripwires.Tripwire(
        adr_path="docs/adr/0002.md",
        kind="command",
        command=(sys.executable, "-c", "import time; time.sleep(2)"),
        expect_exit=0,
        timeout=0.05,
        message="hung",
    )
    timed_out = adr_tripwires.evaluate_command(cmd_timeout, tmp_path, run_commands=True)
    assert timed_out.status == "tripped"
    assert "timed out" in timed_out.detail
    assert "(hung)" in timed_out.detail

    cmd_missing = adr_tripwires.Tripwire(
        adr_path="docs/adr/0002.md",
        kind="command",
        command=("/nonexistent-ratchet-tripwire-bin-xyz",),
        expect_exit=0,
        timeout=5.0,
    )
    errored = adr_tripwires.evaluate_command(cmd_missing, tmp_path, run_commands=True)
    assert errored.status == "error"
    assert "could not run" in errored.detail


def test_loop_breaker_and_cli_modes_in_text_and_json(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    _write_jsonl(
        tmp_path / runrecord.TIMING,
        [
            {"kind": "tier", "key": "tier0", "exit": 1},
            {"key": "", "exit": 1},
            {"key": "lint", "exit": True},
            {"key": "lint", "exit": 1},
            {"key": "lint", "exit": 0},
            {"key": "lint", "exit": 1},
            {"key": "test", "exit": 1},
            {"key": "test", "exit": 2},
        ],
    )
    prompts = adr_tripwires.check_loop_breaker(tmp_path)
    assert len(prompts) == 1
    assert prompts[0].gate == "test"
    assert prompts[0].consecutive_failures == 2
    assert prompts[0].as_dict()["required_hypotheses"] == 2
    assert adr_tripwires.check_loop_breaker(tmp_path, gate="lint") == []

    assert (
        adr_tripwires.main(["adr_tripwires.py", "--root", str(tmp_path), "--check-loop-breaker"])
        == 1
    )
    out = capsys.readouterr().out
    assert "loop-breaker: stop (1 gate(s) failed repeatedly)" in out
    assert "competing hypotheses" in out

    assert (
        adr_tripwires.main(
            [
                "adr_tripwires.py",
                "--root",
                str(tmp_path),
                "--check-loop-breaker",
                "--gate",
                "lint",
                "--json",
            ]
        )
        == 0
    )
    loop_json = json.loads(capsys.readouterr().out)
    assert loop_json == {"triggered": False, "prompts": []}

    assert (
        adr_tripwires.main(
            ["adr_tripwires.py", "--root", str(tmp_path), "--check-loop-breaker", "--gate", "lint"]
        )
        == 0
    )
    assert "loop-breaker: green" in capsys.readouterr().out

    adr_dir = tmp_path / "docs/adr"
    adr_dir.mkdir(parents=True)
    (adr_dir / "0001-check.md").write_text(
        "---\n"
        "status: accepted\n"
        "tripwires:\n"
        "  - kind: telemetry\n"
        "    metric: gate_duration_seconds\n"
        "    gate: test\n"
        '    op: ">"\n'
        "    threshold: 5.0\n"
        "  - kind: command\n"
        f'    command: ["{sys.executable}", "-c", "import sys; sys.exit(0)"]\n'
        "  - kind: bogus\n"
        "---\n# Check\n",
        encoding="utf-8",
    )
    assert adr_tripwires.main(["adr_tripwires.py", "--root", str(tmp_path)]) == 1
    text_out = capsys.readouterr().out
    assert "adr-tripwires: red" in text_out
    assert "[error]" in text_out

    assert (
        adr_tripwires.main(
            ["adr_tripwires.py", "--root", str(tmp_path), "--run-commands", "--json"]
        )
        == 1
    )
    red_json = json.loads(capsys.readouterr().out)
    assert red_json["verdict"] == "red"
    assert any(item["status"] == "ok" for item in red_json["evaluations"])

    (adr_dir / "0001-check.md").write_text(
        "---\n"
        "status: accepted\n"
        "tripwire:\n"
        "  kind: command\n"
        f'  command: ["{sys.executable}", "-c", "import sys; sys.exit(0)"]\n'
        "---\n# Green\n",
        encoding="utf-8",
    )
    assert (
        adr_tripwires.main(
            ["adr_tripwires.py", "--root", str(tmp_path), "--run-commands", "--json"]
        )
        == 0
    )
    green_json = json.loads(capsys.readouterr().out)
    assert green_json["verdict"] == "green"

    (adr_dir / "0001-check.md").write_text(
        "---\n"
        "status: accepted\n"
        "tripwire:\n"
        "  kind: command\n"
        f'  command: ["{sys.executable}", "-c", "import sys; sys.exit(1)"]\n'
        "---\n# Tripped\n",
        encoding="utf-8",
    )
    assert adr_tripwires.main(["adr_tripwires.py", "--root", str(tmp_path), "--run-commands"]) == 1
    assert "[refuted]" in capsys.readouterr().out
