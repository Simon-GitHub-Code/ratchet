from __future__ import annotations

import asyncio
import dataclasses
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

import first_hour_fakes as fakes
import pytest

import run as first_hour_run
from first_hour import harness, persona, sandbox, scenarios, steps


@pytest.fixture(autouse=True)
def _own_temp(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path))


def _operator_with_companions(where: Path) -> harness.Operator:
    companion_dir = where / "companion-src" / "pstack"
    (companion_dir / ".claude-plugin").mkdir(parents=True)
    (companion_dir / ".claude-plugin" / "plugin.json").write_text(
        json.dumps({"name": "pstack", "version": "1.0.0"}), encoding="utf-8"
    )
    base = fakes.operator(where)
    companion = sandbox.Plugin(
        key="pstack@pstack-claude",
        version="1.0.0",
        commit="a" * 40,
        path=companion_dir,
        source={"source": "github", "repo": "example/pstack"},
    )
    return dataclasses.replace(base, plugins=[companion])


def test_shipped_scenarios_load_by_stem_and_path_and_list_from_cli(
    capsys: pytest.CaptureFixture[str],
) -> None:
    assert scenarios.names() == ["brownfield", "forge-upgrade", "standalone"]
    assert first_hour_run.main(["run.py", "scenarios"]) == 0
    lines = capsys.readouterr().out.splitlines()
    assert [line.split("\t")[0] for line in lines] == ["brownfield", "forge-upgrade", "standalone"]

    explicit = scenarios.load(str(scenarios.SCENARIOS / "brownfield.toml"))
    assert explicit == scenarios.load("brownfield")
    assert explicit.kind is scenarios.ScenarioKind.BROWNFIELD
    assert "tests/test_legacy.py" in explicit.seed_files
    assert scenarios.load("standalone").companions is False
    assert scenarios.load("forge-upgrade").bare_remote is True
    assert scenarios.load("forge-upgrade").initial_pin == "0.11.0"


def test_brownfield_scenario_preserves_legacy_code_and_tests_through_adoption(
    tmp_path: Path,
) -> None:
    plugin_dir = fakes.plugin(tmp_path / "checkout")
    scenario = scenarios.load("brownfield")
    operator = _operator_with_companions(tmp_path / "op")
    config = harness.Config(
        plugin=plugin_dir,
        root=tmp_path / "run",
        persona=persona.load(scenario.persona),
        budget=steps.Budget(),
        scenario=scenario,
    )
    run = harness.setup(config, operator, os.environ)
    run.sandboxed = False
    run.env.update(fakes.GIT_ENV)

    app = run.layout.app
    assert (app / "server.py").is_file()
    assert (app / "tests" / "test_legacy.py").is_file()
    assert "fail_under = 60" in (app / "pyproject.toml").read_text(encoding="utf-8")
    assert "legacy_unused_helper" in (app / "server.py").read_text(encoding="utf-8")

    legacy_check = "import tests.test_legacy as t; t.test_normalize_link_strips_whitespace()"
    check = subprocess.run(
        [sys.executable, "-c", legacy_check],
        cwd=app,
        capture_output=True,
        text=True,
        check=False,
    )
    assert check.returncode == 0, check.stderr

    fakes.git(app, "switch", "-q", "-c", "feature/1-save", "main")
    (app / "AGENTS.md").write_text("# Legacy\n\nratchet:method\n", encoding="utf-8")
    fakes.git(app, "add", "AGENTS.md")
    fakes.git(app, "commit", "-q", "-m", "chore(ratchet): adopt method on brownfield repo")
    fakes.git(app, "switch", "-q", "main")

    metrics = asyncio.run(harness.drive(run, operator, fakes.Models()))
    assert metrics["stop"]["reason"] == "usable-merged"
    assert metrics["meta"]["scenario"] == "brownfield"
    assert metrics["meta"]["seed"]["seeded"] is True
    assert "pstack" in metrics["meta"]["plugins"]
    assert (app / "tests" / "test_legacy.py").is_file()
    assert metrics["app"]["slice"] == "works"


def test_standalone_scenario_runs_end_to_end_with_zero_companions_installed(
    tmp_path: Path,
) -> None:
    plugin_dir = fakes.plugin(tmp_path / "checkout")
    scenario = scenarios.load("standalone")
    operator = _operator_with_companions(tmp_path / "op")
    config = harness.Config(
        plugin=plugin_dir,
        root=tmp_path / "run",
        persona=persona.load(scenario.persona),
        budget=steps.Budget(),
        scenario=scenario,
    )
    run = harness.setup(config, operator, os.environ)
    run.sandboxed = False
    run.env.update(fakes.GIT_ENV)

    installed = json.loads(
        (run.layout.plugins / "installed_plugins.json").read_text(encoding="utf-8")
    )
    enabled = json.loads((run.layout.config / "settings.json").read_text(encoding="utf-8"))
    assert list(installed["plugins"]) == ["ratchet@ratchet"]
    assert enabled["enabledPlugins"] == {"ratchet@ratchet": True}
    assert not (run.layout.app / ".git").exists()

    metrics = asyncio.run(harness.drive(run, operator, fakes.Models()))
    assert metrics["stop"]["reason"] == "usable-merged"
    assert metrics["meta"]["scenario"] == "standalone"
    assert metrics["meta"]["plugins"] == {}
    assert metrics["meta"]["seed"] == {
        "seeded": False,
        "files": [],
        "commit": None,
        "remote": None,
    }
    assert metrics["app"]["slice"] == "works"


def test_forge_upgrade_scenario_pushes_to_bare_remote_and_upgrades_pin(
    tmp_path: Path,
) -> None:
    plugin_dir = fakes.plugin(tmp_path / "checkout")
    scenario = scenarios.load("forge-upgrade")
    operator = _operator_with_companions(tmp_path / "op")
    config = harness.Config(
        plugin=plugin_dir,
        root=tmp_path / "run",
        persona=persona.load(scenario.persona),
        budget=steps.Budget(),
        scenario=scenario,
    )
    run = harness.setup(config, operator, os.environ)
    run.sandboxed = False
    run.env.update(fakes.GIT_ENV)

    assert run.layout.bare_remote is True
    assert run.layout.remote in run.layout.writable
    assert (run.layout.remote / "HEAD").is_file()
    origin_url = fakes.git(run.layout.app, "remote", "get-url", "origin")
    assert Path(origin_url) == run.layout.remote

    result = scenarios.simulate_bare_pr_and_upgrade(
        run.layout.app, current_plugin=run.layout.pinned
    )
    assert "0.11.0" in str(result["old_pin"])
    assert result["new_version"] == "9.9.9"
    assert result["merged_commit"] == result["remote_main"]
    binding_text = (run.layout.app / "docs" / "process" / "binding.md").read_text(encoding="utf-8")
    ci_text = (run.layout.app / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    assert str(result["new_pin"]) in binding_text
    assert str(result["new_commit"]) in ci_text
    remote_head = fakes.git(run.layout.remote, "rev-parse", "refs/heads/main")
    assert remote_head == result["merged_commit"]


def test_seed_repository_default_remote_and_upgrade_without_existing_pin(tmp_path: Path) -> None:
    plugin_dir = fakes.plugin(tmp_path / "checkout")
    bare_scenario = dataclasses.replace(
        scenarios.load("forge-upgrade"),
        seed_files={
            "docs/process/binding.md": "# Binding\n\n- Default branch: `main`\n",
            ".github/workflows/ci.yml": "name: ci\n",
        },
    )
    app = tmp_path / "work" / "app"
    seeded = scenarios.seed_repository(app, bare_scenario)
    assert seeded["seeded"] is True
    assert seeded["remote"] == str(tmp_path / "work" / "origin.git")

    upgraded = scenarios.simulate_bare_pr_and_upgrade(app, current_plugin=plugin_dir)
    assert upgraded["old_pin"] == ""
    assert upgraded["merged_commit"] == upgraded["remote_main"]
