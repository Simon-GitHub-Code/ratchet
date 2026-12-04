from __future__ import annotations

import shutil
import subprocess
from typing import TYPE_CHECKING

import conformance
import ratchet_run
from tests import repos
from tests.test_conformance import pristine

if TYPE_CHECKING:
    from pathlib import Path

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
    assert template_count >= 15
    justfile.write_text(after, encoding="utf-8")
    assert conformance.findings(repo) == []
