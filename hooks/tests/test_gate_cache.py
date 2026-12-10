from __future__ import annotations

import json
import runpy
import sys
from pathlib import Path

import pytest

import gate_cache


def _py_cmd(code: str) -> list[str]:
    return [sys.executable, "-c", code]


def test_gate_cache_caches_green_runs_replays_output_and_invalidates_on_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv("CI", raising=False)
    monkeypatch.delenv("RATCHET_NO_GATE_CACHE", raising=False)
    src = tmp_path / "src"
    src.mkdir()
    (src / "__pycache__").mkdir()
    (src / "__pycache__" / "ignored.py").write_text("x\n", encoding="utf-8")
    target = src / "a.py"
    target.write_text("v1\n", encoding="utf-8")
    (src / "note.md").write_text("ignored\n", encoding="utf-8")
    link = src / "link.py"
    link.symlink_to("a.py")
    future_ns = target.stat().st_ctime_ns + gate_cache.RACY_NS + 1_000_000
    monkeypatch.setattr(gate_cache.time, "time_ns", lambda: future_ns)
    count = tmp_path / "count.txt"
    script = (
        f"import pathlib, sys; p = pathlib.Path({str(count)!r}); "
        "n = int(p.read_text()) + 1 if p.exists() else 1; p.write_text(str(n)); "
        "sys.stdout.write(f'out-{n}\\n'); sys.stderr.write(f'err-{n}\\n')"
    )
    argv = [
        "--key",
        "lint/fast",
        "--root",
        str(tmp_path),
        "--input",
        "src:.py",
        "--input",
        "src/note.md",
        "--input",
        "missing.cfg",
        "--env",
        "EXTRA_FLAG",
        "--version-cmd",
        f"{sys.executable} -c \"print('v1')\"",
        "--",
        *_py_cmd(script),
    ]
    assert gate_cache.main(argv) == 0
    first = capsys.readouterr()
    assert (first.out, first.err) == ("out-1\n", "err-1\n")
    assert count.read_text(encoding="utf-8") == "1"

    assert gate_cache.main(argv) == 0
    second = capsys.readouterr()
    assert (second.out, second.err) == ("out-1\n", "err-1\n")
    assert count.read_text(encoding="utf-8") == "1"

    cache_file = tmp_path / gate_cache.DEFAULT_CACHE_DIR / "lint_fast.json"
    saved = json.loads(cache_file.read_text(encoding="utf-8"))
    assert "src/a.py" in saved["stat"]
    assert "src/link.py" not in saved["stat"]

    monkeypatch.setenv("RATCHET_BITING", "1")
    target.write_text("v2\n", encoding="utf-8")
    monkeypatch.setattr(gate_cache.time, "time_ns", lambda: target.stat().st_ctime_ns)
    assert gate_cache.main(argv) == 0
    third = capsys.readouterr()
    assert (third.out, third.err) == ("out-2\n", "err-2\n")
    assert count.read_text(encoding="utf-8") == "2"

    saved_racy = json.loads(cache_file.read_text(encoding="utf-8"))
    assert "src/a.py" not in saved_racy["stat"]


def test_gate_cache_bypasses_in_ci_or_opt_out_and_never_caches_failures(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv("CI", raising=False)
    monkeypatch.delenv("RATCHET_NO_GATE_CACHE", raising=False)
    cache_dir = tmp_path / "abs-cache"
    (tmp_path / "file.txt").write_text("ok\n", encoding="utf-8")
    ok_argv = [
        "--key",
        "check",
        "--root",
        str(tmp_path),
        "--cache-dir",
        str(cache_dir),
        "--input",
        "file.txt",
        "--",
        *_py_cmd("import sys; sys.stdout.write('')"),
    ]
    assert gate_cache.main(ok_argv) == 0
    assert (cache_dir / "check.json").is_file()
    assert gate_cache.main(ok_argv) == 0
    captured = capsys.readouterr()
    assert (captured.out, captured.err) == ("", "")

    fail_argv = [
        "--key",
        "check",
        "--root",
        str(tmp_path),
        "--cache-dir",
        str(cache_dir),
        "--input",
        "file.txt",
        "--",
        *_py_cmd("import sys; sys.stderr.write('boom\\n'); sys.exit(3)"),
    ]
    assert gate_cache.main(fail_argv) == 3
    assert not (cache_dir / "check.json").exists()
    assert capsys.readouterr().err == "boom\n"

    monkeypatch.setenv("CI", "true")
    assert gate_cache.main(ok_argv) == 0
    assert not (cache_dir / "check.json").exists()

    monkeypatch.delenv("CI")
    monkeypatch.setenv("RATCHET_NO_GATE_CACHE", "1")
    assert gate_cache.main(ok_argv) == 0
    assert not (cache_dir / "check.json").exists()


def test_gate_cache_handles_corrupt_cache_walk_dir_errors_and_cli_entry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("CI", raising=False)
    monkeypatch.delenv("RATCHET_NO_GATE_CACHE", raising=False)
    rel_cache = Path("rel-cache")
    (tmp_path / "dir").mkdir()
    (tmp_path / "dir/one.txt").write_text("1\n", encoding="utf-8")
    (tmp_path / "dir/two.log").write_text("2\n", encoding="utf-8")
    cache_file = tmp_path / rel_cache / "gate.json"
    cache_file.parent.mkdir(parents=True)
    cache_file.write_text("{not-json", encoding="utf-8")
    assert gate_cache.load_cache(cache_file) == {}
    cache_file.write_text("[]", encoding="utf-8")
    assert gate_cache.load_cache(cache_file) == {}

    argv = [
        "--key",
        "...",
        "--root",
        str(tmp_path),
        "--cache-dir",
        str(rel_cache),
        "--input",
        "dir",
        "--",
        *_py_cmd("pass"),
    ]
    assert gate_cache.main(argv) == 0
    assert cache_file.is_file()

    def fail_replace(_self: Path, _target: Path) -> Path:
        raise PermissionError

    monkeypatch.setattr(Path, "replace", fail_replace)
    with pytest.raises(PermissionError):
        gate_cache.write_cache(cache_file, {"a": 1})
    monkeypatch.undo()

    with pytest.raises(SystemExit) as missing_cmd:
        gate_cache.main(["--key", "k"])
    assert missing_cmd.value.code == 2

    monkeypatch.setattr(sys, "argv", ["gate_cache.py", *argv])
    with pytest.raises(SystemExit) as entry:
        runpy.run_path(gate_cache.__file__, run_name="__main__")
    assert entry.value.code == 0


def test_gate_cache_skips_build_dirs_handles_missing_version_cmd_caps_output_and_reports(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv("CI", raising=False)
    monkeypatch.delenv("RATCHET_NO_GATE_CACHE", raising=False)
    src = tmp_path / "src"
    src.mkdir()
    (src / "real.py").write_text("x = 1\n", encoding="utf-8")
    for skipped in (
        "node_modules",
        ".venv",
        ".venv-floor",
        "target",
        "dist",
        "build",
        ".next",
        ".ratchet",
        ".mypy_cache",
        ".ruff_cache",
        ".pytest_cache",
    ):
        folder = src / skipped
        folder.mkdir()
        (folder / "noise.py").write_text("ignored\n", encoding="utf-8")
    first_hash, _ = gate_cache.inputs_digest(tmp_path, ["src"])
    (src / "node_modules" / "noise.py").write_text("changed\n", encoding="utf-8")
    second_hash, _ = gate_cache.inputs_digest(tmp_path, ["src"])
    assert first_hash == second_hash

    monkeypatch.setattr(gate_cache, "MAX_CACHED_BYTES", 16)
    report_rel = Path(".ratchet/cache-timing.jsonl")
    argv = [
        "--key",
        "streamed",
        "--root",
        str(tmp_path),
        "--input",
        "src",
        "--version-cmd",
        "nonexistent-tool-xyz-588 --version",
        "--report",
        str(report_rel),
        "--",
        *_py_cmd(
            "import sys; sys.stdout.write('A' * 10000); sys.stdout.flush();"
            " sys.stderr.write('B' * 30)"
        ),
    ]
    assert gate_cache.main(argv) == 0
    first = capsys.readouterr()
    assert first.out == "A" * 10000
    assert first.err == "B" * 30
    saved = json.loads((tmp_path / gate_cache.DEFAULT_CACHE_DIR / "streamed.json").read_text())
    assert saved["stdout"] == "A" * 16
    assert saved["stderr"] == "B" * 16

    assert gate_cache.main(argv) == 0
    second = capsys.readouterr()
    assert second.out == "A" * 16
    assert second.err == "B" * 16

    abs_report = tmp_path / "abs-timing.jsonl"
    monkeypatch.setenv("CI", "1")
    assert (
        gate_cache.main(
            [
                "--key",
                "streamed",
                "--root",
                str(tmp_path),
                "--report",
                str(abs_report),
                "--",
                *_py_cmd("pass"),
            ]
        )
        == 0
    )
    records = [
        json.loads(line)
        for line in (tmp_path / report_rel).read_text(encoding="utf-8").splitlines()
    ]
    assert [(r["kind"], r["key"], r["outcome"], r["status"]) for r in records] == [
        ("gate-cache", "streamed", "miss", 0),
        ("gate-cache", "streamed", "hit", 0),
    ]
    bypass_records = [
        json.loads(line) for line in abs_report.read_text(encoding="utf-8").splitlines()
    ]
    assert [(r["outcome"], r["status"]) for r in bypass_records] == [("bypass", 0)]
