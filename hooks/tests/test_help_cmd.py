import json
from pathlib import Path

import pytest

import help_cmd
from tests.repos import repository

PLUGIN = Path(__file__).resolve().parents[2]
SKILLS = PLUGIN / "skills"


def test_help_skill_runs_help_cmd_and_lists_all_shipped_commands() -> None:
    text = (SKILLS / "help/SKILL.md").read_text(encoding="utf-8")
    assert "disable-model-invocation: true" in text
    assert 'scripts/help_cmd.py" --root .' in text
    shipped = {
        path.parent.name for path in SKILLS.glob("*/SKILL.md") if path.parent.name != "method"
    }
    assert shipped == set(help_cmd.BY_NAME)


def test_normalize_command() -> None:
    assert help_cmd.normalize_command("/ratchet:doctor") == "doctor"
    assert help_cmd.normalize_command("ratchet:Drain") == "drain"
    assert help_cmd.normalize_command("  status ") == "status"


def test_help_overview_and_per_command_text_and_json(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    root = repository(
        tmp_path / "repo",
        {
            "AGENTS.md": "Load `ratchet:method`.\n",
            "docs/process/binding.md": "# Binding\n",
        },
    )

    assert help_cmd.main(["help_cmd.py", "--root", str(root), "--home", str(tmp_path)]) == 0
    out = capsys.readouterr().out
    assert "Ratchet Method" in out
    assert "Adopt & Setup:" in out
    assert "Daily Work:" in out
    assert "Audit & Health:" in out
    assert "Maintenance & Disputes:" in out
    assert "/ratchet:drain" in out
    assert "none (standalone)" in out

    monkeypatch.setattr(help_cmd.companions, "installed_plugins", lambda **_kw: {"pstack"})
    monkeypatch.setattr(help_cmd.companions, "check_all", lambda **_kw: ["slug drift"])
    assert help_cmd.main(["help_cmd.py", "--root", str(root), "--home", str(tmp_path)]) == 0
    drifted_out = capsys.readouterr().out
    assert "pstack [1 issue(s)]" in drifted_out

    assert (
        help_cmd.main(["help_cmd.py", "--root", str(root), "--home", str(tmp_path), "--json"]) == 0
    )
    overview_json = json.loads(capsys.readouterr().out)
    assert overview_json["context"]["mode"] == "method"
    assert set(overview_json["stages"]) == set(help_cmd.STAGES)

    assert (
        help_cmd.main(
            ["help_cmd.py", "--root", str(root), "--home", str(tmp_path), "--command", "doctor"]
        )
        == 0
    )
    cmd_out = capsys.readouterr().out
    assert "/ratchet:doctor" in cmd_out
    assert "see also:" in cmd_out

    no_see_also = help_cmd.CommandDoc(
        "solo", "Daily Work", "Solo", "/ratchet:solo", ("/ratchet:solo",)
    )
    solo_text = help_cmd.render_command_text(
        no_see_also, help_cmd.repo_context(root, home=tmp_path)
    )
    assert "see also:" not in solo_text

    assert (
        help_cmd.main(
            [
                "help_cmd.py",
                "--root",
                str(root),
                "--home",
                str(tmp_path),
                "--command",
                "/ratchet:dispute",
                "--json",
            ]
        )
        == 0
    )
    cmd_json = json.loads(capsys.readouterr().out)
    assert cmd_json["command"]["name"] == "dispute"

    assert (
        help_cmd.main(
            ["help_cmd.py", "--root", str(root), "--home", str(tmp_path), "--command", "nope"]
        )
        == 2
    )
    assert "unknown command 'nope'" in capsys.readouterr().err

    safety = tmp_path / "safety"
    safety.mkdir()
    assert help_cmd.main(["help_cmd.py", "--root", str(safety), "--home", str(tmp_path)]) == 0
    assert "Ratchet Safety" in capsys.readouterr().out

    assert (
        help_cmd.main(
            [
                "help_cmd.py",
                "--root",
                str(root),
                "--home",
                str(tmp_path),
                "--command",
                "/ratchet:conjecture",
                "--json",
            ]
        )
        == 0
    )
    alias_json = json.loads(capsys.readouterr().out)
    assert alias_json["command"]["name"] == "spec"
