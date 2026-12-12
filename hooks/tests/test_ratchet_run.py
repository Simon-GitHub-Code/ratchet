from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path
from typing import TYPE_CHECKING

import conformance
import gatelib
import ratchet_run
import runrecord
from tests import repos
from tests.test_conformance import pristine

if TYPE_CHECKING:
    import pytest


def test_ratchet_run_help_list_version_and_unknown(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert ratchet_run.main(["ratchet_run.py"]) == 0
    assert "Available commands:" in capsys.readouterr().out

    assert ratchet_run.main(["ratchet_run.py", "--help"]) == 0
    help_out = capsys.readouterr().out
    assert "usage: ratchet_run.py" in help_out
    assert "--version" in help_out
    assert "build-cache" in help_out

    assert ratchet_run.main(["ratchet_run.py", "--list"]) == 0
    lines = capsys.readouterr().out.splitlines()
    listed = {line.split()[0] for line in lines}
    assert {
        "anti-tautology",
        "application-types",
        "build-cache",
        "companions",
        "conformance",
        "criteria-digest",
        "documents",
        "dst",
        "formal",
        "formal-deep",
        "guard-diff",
        "high-assurance",
        "merge-ready",
        "plugin-pin",
        "report",
        "timed",
        "with-pgroup",
        "with-service",
    } <= listed
    assert all(len(line.split(None, 1)) == 2 for line in lines)
    for script, _defaults in ratchet_run.COMMANDS.values():
        assert (ratchet_run.SCRIPTS_DIR / script).is_file(), script

    expected_version = json.loads(
        (ratchet_run.PLUGIN_ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8")
    )["version"]
    assert ratchet_run.main(["ratchet_run.py", "--version"]) == 0
    assert capsys.readouterr().out == f"ratchet {expected_version}\n"
    assert ratchet_run.plugin_version(tmp_path) == "unknown"
    bad_plugin = tmp_path / "bad"
    (bad_plugin / ".claude-plugin").mkdir(parents=True)
    (bad_plugin / ".claude-plugin/plugin.json").write_text('{"version": ""}', encoding="utf-8")
    assert ratchet_run.plugin_version(bad_plugin) == "unknown"

    assert ratchet_run.main(["ratchet_run.py", "--timing"]) == 2
    assert "--timing requires a path" in capsys.readouterr().err

    assert ratchet_run.main(["ratchet_run.py", "no-such-cmd"]) == 2
    assert "unknown command 'no-such-cmd'" in capsys.readouterr().err


def test_ratchet_run_dispatches_commands_and_guard_diff(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen: list[list[str]] = []
    monkeypatch.delenv(ratchet_run.TIMED_BY_RUNNER_ENV, raising=False)
    monkeypatch.delenv(ratchet_run.BUDGET_GROUP_ENV, raising=False)
    monkeypatch.chdir(tmp_path)
    real_run = subprocess.run

    def fake_run(
        cmd: list[str], *args: object, **kwargs: object
    ) -> subprocess.CompletedProcess[object]:
        if cmd and cmd[0] == "git":
            return real_run(cmd, *args, **kwargs)  # type: ignore[arg-type]
        assert kwargs.get("check") is False
        env = kwargs.get("env")
        assert isinstance(env, dict)
        assert env["RATCHET_PLUGIN_DIR"] == str(ratchet_run.PLUGIN_ROOT)
        seen.append(cmd)
        return subprocess.CompletedProcess(cmd, 1)

    monkeypatch.setattr(subprocess, "run", fake_run)

    assert ratchet_run.main(["ratchet_run.py", "settings-check", "--root", str(tmp_path)]) == 1
    assert seen[-1][-3:] == ["--check", "--root", str(tmp_path)]
    assert "-B" in seen[-1]
    assert seen[-1][4].endswith("scripts/settings_rules.py")
    assert not (tmp_path / runrecord.TIMING).exists()

    assert ratchet_run.main(["ratchet_run.py", "guard-diff"]) == 0
    assert any("ratchet_guards" in arg for arg in seen[-1])

    assert ratchet_run.main(["ratchet_run.py", "guard-diff", "--strict"]) == 1
    assert "--strict" in seen[-1]


def test_ratchet_run_emits_standalone_timing_rows_with_runner_guards(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = repos.repository(tmp_path / "repo")
    monkeypatch.delenv(ratchet_run.TIMED_BY_RUNNER_ENV, raising=False)
    monkeypatch.delenv(ratchet_run.BUDGET_GROUP_ENV, raising=False)
    real_run = subprocess.run

    def fake_run(
        cmd: list[str], *args: object, **kwargs: object
    ) -> subprocess.CompletedProcess[object]:
        if cmd and cmd[0] == "git":
            return real_run(cmd, *args, **kwargs)  # type: ignore[arg-type]
        return subprocess.CompletedProcess(cmd, 1)

    monkeypatch.setattr(subprocess, "run", fake_run)
    monkeypatch.chdir(repo)
    assert ratchet_run.main(["ratchet_run.py", "guard-diff"]) == 0
    assert ratchet_run.main(["ratchet_run.py", "settings-check", f"--root={repo}"]) == 1
    rows = list(runrecord.read(repo / runrecord.TIMING))
    assert len(rows) == 2
    assert (rows[0]["key"], rows[0]["status"], rows[0]["exit"], rows[0]["standalone"]) == (
        "guard-diff",
        "unbounded",
        0,
        True,
    )
    assert rows[0]["ceiling"] is None
    assert {"at", "run", "tree", "seconds"} <= rows[0].keys()
    assert (rows[1]["key"], rows[1]["status"], rows[1]["exit"]) == ("settings-check", "failed", 1)

    assert ratchet_run.main(["ratchet_run.py", "--no-timing", "guard-diff"]) == 0
    assert len(list(runrecord.read(repo / runrecord.TIMING))) == 2

    assert ratchet_run.main(["ratchet_run.py", "parallel", "--", "lint"]) == 1
    assert len(list(runrecord.read(repo / runrecord.TIMING))) == 2

    monkeypatch.setenv(ratchet_run.TIMED_BY_RUNNER_ENV, "1")
    assert ratchet_run.main(["ratchet_run.py", "guard-diff"]) == 0
    assert len(list(runrecord.read(repo / runrecord.TIMING))) == 2
    monkeypatch.delenv(ratchet_run.TIMED_BY_RUNNER_ENV)

    custom_rel = Path("custom-timing.jsonl")
    assert ratchet_run.main(["ratchet_run.py", "--timing", str(custom_rel), "guard-diff"]) == 0
    assert len(list(runrecord.read(repo / custom_rel))) == 1

    custom_abs = tmp_path / "abs-timing.jsonl"
    assert ratchet_run.main(["ratchet_run.py", f"--timing={custom_abs}", "guard-diff"]) == 0
    assert len(list(runrecord.read(custom_abs))) == 1

    state_only = tmp_path / "state-only"
    (state_only / gatelib.STATE).mkdir(parents=True)
    assert (
        ratchet_run._timing_destination(  # noqa: SLF001 # -- verifies repo root heuristics directly
            "commits", state_only, explicit=None, disabled=False
        )
        == state_only / runrecord.TIMING
    )


def test_simplify_justfile_rewrites_boilerplate_and_stays_conformant(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    sample = (
        'ratchet_plugin := "$RATCHET_PLUGIN_DIR"\n\n'
        "ratchet-lowered: _plugin\n"
        '    {{plugin_py}} "{{ratchet_plugin}}/scripts/lowered.py"\n\n'
        "guard-diff: _plugin\n"
        f"    {ratchet_run.GUARD_DIFF_LINE}\n\n"
        "flags: _plugin\n"
        '    {{plugin_py}} "{{ratchet_plugin}}/scripts/flags.py" --used-in src/app\n\n'
        "flags-expired: _plugin\n"
        '    {{plugin_py}} "{{ratchet_plugin}}/scripts/flags.py" --expired\n\n'
        "comments: _plugin\n"
        '    {{plugin_py}} "{{ratchet_plugin}}/scripts/comments.py" --files | cat\n\n'
        "chained: _plugin\n"
        '    {{plugin_py}} "{{ratchet_plugin}}/scripts/commits.py"; true\n'
    )
    target = tmp_path / "justfile"
    target.write_text(sample, encoding="utf-8")

    assert ratchet_run.main(["ratchet_run.py", "--simplify-justfile", str(target), "--check"]) == 1
    assert "4 lines can be simplified" in capsys.readouterr().out

    assert ratchet_run.main(["ratchet_run.py", "--simplify-justfile", str(target)]) == 0
    assert "simplified 4 lines" in capsys.readouterr().out

    simplified = target.read_text(encoding="utf-8")
    assert ratchet_run.RATCHET_RUN_DECL in simplified
    assert "    {{ratchet_run}} ratchet-lowered\n" in simplified
    assert "    {{ratchet_run}} guard-diff\n" in simplified
    assert "    {{ratchet_run}} flags --used-in src/app\n" in simplified
    assert "    {{ratchet_run}} flags-expired\n" in simplified
    assert 'comments.py" --files | cat' in simplified
    assert 'commits.py"; true' in simplified

    assert ratchet_run.main(["ratchet_run.py", "--simplify-justfile", str(target)]) == 0
    assert "already simplified" in capsys.readouterr().out

    no_plugin_var = 'commits:\n    {{plugin_py}} "{{ratchet_plugin}}/scripts/commits.py"\n'
    rewritten, count = ratchet_run.simplify_justfile(no_plugin_var)
    assert count == 1
    assert rewritten.startswith(f"{ratchet_run.RATCHET_RUN_DECL}\n")

    has_decl = f"{ratchet_run.RATCHET_RUN_DECL}\n{no_plugin_var}"
    rewritten_with_decl, count2 = ratchet_run.simplify_justfile(has_decl)
    assert count2 == 1
    assert rewritten_with_decl.count(ratchet_run.RATCHET_RUN_DECL) == 1

    repo = repos.repository(tmp_path / "pristine")
    shutil.copytree(pristine(), repo, symlinks=True, dirs_exist_ok=True)
    justfile = repo / "justfile"
    after, template_count = ratchet_run.simplify_justfile(justfile.read_text(encoding="utf-8"))
    assert template_count == 0
    justfile.write_text(after, encoding="utf-8")
    assert conformance.findings(repo) == []

    legacy_block = (
        'plugin_py := "python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode"\n'
        'ratchet_plugin := "$RATCHET_PLUGIN_DIR"\n'
        + "\n".join(
            f'{name}:\n    {{{{plugin_py}}}} "{{{{ratchet_plugin}}}}/scripts/{entry[0]}"'
            for name, entry in sorted(ratchet_run.COMMANDS.items())
            if isinstance(entry, tuple) and entry[0].endswith(".py") and entry[1] == ()
        )
        + "\n"
    )
    simplified, legacy_count = ratchet_run.simplify_justfile(legacy_block)
    assert legacy_count >= 10
    assert "{{ratchet_run}}" in simplified
