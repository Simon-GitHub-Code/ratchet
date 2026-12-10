import json
from collections.abc import Sequence
from pathlib import Path

import pytest

import status
from tests.repos import commit, git, repository, write

PLUGIN = Path(__file__).resolve().parents[2]
SKILLS = PLUGIN / "skills"


def test_status_skill_runs_status_script() -> None:
    text = (SKILLS / "status/SKILL.md").read_text(encoding="utf-8")
    assert "disable-model-invocation: true" in text
    assert 'scripts/status.py" --root .' in text


def test_mode_detection_and_pr_ci_helpers(tmp_path: Path) -> None:
    assert status.detect_mode(tmp_path, is_git=False) == "safety (not a git repo)"
    assert status.detect_mode(tmp_path, is_git=True) == "safety"
    (tmp_path / "AGENTS.md").write_text("Load `ratchet:method`.\n", encoding="utf-8")
    assert status.detect_mode(tmp_path, is_git=True) == "initializing"
    (tmp_path / "docs/process").mkdir(parents=True)
    (tmp_path / "docs/process/binding.md").write_text("# Binding\n", encoding="utf-8")
    assert status.detect_mode(tmp_path, is_git=True) == "method"

    assert status._parse_json_list(None) is None  # noqa: SLF001
    assert status._parse_json_list("{bad") is None  # noqa: SLF001
    assert status._parse_json_list("{}") is None  # noqa: SLF001
    assert status._parse_json_list('[{"a": 1}, "skip"]') == [{"a": 1}]  # noqa: SLF001

    assert status._summarize_pr("feat/x", None, forge=False) == "no forge"  # noqa: SLF001
    assert status._summarize_pr("(detached)", None, forge=True) == "none"  # noqa: SLF001
    assert status._summarize_pr("feat/x", None, forge=True) == "offline"  # noqa: SLF001
    assert status._summarize_pr("feat/x", lambda _a: None, forge=True) == "unavailable"  # noqa: SLF001
    assert status._summarize_pr("feat/x", lambda _a: "[]", forge=True) == "none"  # noqa: SLF001
    pr_open = status._summarize_pr(  # noqa: SLF001
        "feat/x",
        lambda _a: json.dumps([{"number": 42, "url": "https://x/42", "isDraft": True}]),
        forge=True,
    )
    assert pr_open == "#42 (draft) https://x/42"
    pr_no_url = status._summarize_pr(  # noqa: SLF001
        "feat/x",
        lambda _a: json.dumps([{"number": True}]),
        forge=True,
    )
    assert pr_no_url == "open"


def test_ci_and_thresholds_helpers(tmp_path: Path) -> None:
    assert status._summarize_ci("feat/x", None, forge=False) == "no forge"  # noqa: SLF001
    assert status._summarize_ci("", None, forge=True) == "none"  # noqa: SLF001
    assert status._summarize_ci("feat/x", None, forge=True) == "offline"  # noqa: SLF001
    assert status._summarize_ci("feat/x", lambda _a: None, forge=True) == "unavailable"  # noqa: SLF001
    assert status._summarize_ci("feat/x", lambda _a: "[]", forge=True) == "no runs"  # noqa: SLF001
    ci_red = status._summarize_ci(  # noqa: SLF001
        "feat/x",
        lambda _a: json.dumps(
            [
                {"status": "completed", "conclusion": "failure"},
                {"status": "in_progress", "conclusion": None},
            ]
        ),
        forge=True,
    )
    assert ci_red == "red (1 failed, 1 running)"
    ci_run = status._summarize_ci(  # noqa: SLF001
        "feat/x",
        lambda _a: json.dumps([{"status": "queued", "conclusion": None}]),
        forge=True,
    )
    assert ci_run == "running (1 in progress)"
    ci_green = status._summarize_ci(  # noqa: SLF001
        "feat/x",
        lambda _a: json.dumps([{"status": "completed", "conclusion": "success"}]),
        forge=True,
    )
    assert ci_green == "green (1 recent)"

    assert status._summarize_thresholds(tmp_path) == (None, 0, "unset")  # noqa: SLF001
    thresholds = tmp_path / "quality/thresholds.toml"
    thresholds.parent.mkdir(parents=True)
    thresholds.write_text("[broken\n", encoding="utf-8")
    assert status._summarize_thresholds(tmp_path) == (None, 0, "invalid toml")  # noqa: SLF001
    thresholds.write_text("ceilings = 1\n[change_size]\n", encoding="utf-8")
    assert status._summarize_thresholds(tmp_path) == (None, 0, "default")  # noqa: SLF001
    thresholds.write_text(
        "[ceilings]\nloop = 1\nseconds = 2\n"
        "[change_size]\nproduct_lines = 400\nproduct_files = 10\n",
        encoding="utf-8",
    )
    assert status._summarize_thresholds(tmp_path) == (None, 0, "400 lines, 10 files")  # noqa: SLF001
    thresholds.write_text(
        "[ceilings.loop]\nseconds = 120\n[ceilings.seconds]\nlint = 10\nbad = true\n"
        "[change_size]\nproduct_lines = 400\nproduct_lines_hard = 800\n"
        "product_files = 10\nproduct_files_hard = 20\n",
        encoding="utf-8",
    )
    assert status._summarize_thresholds(tmp_path) == (120.0, 1, "400/800 lines, 10/20 files")  # noqa: SLF001


def test_collect_and_main_rendering(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    loose = tmp_path / "loose"
    loose.mkdir()
    loose_info = status.collect(loose, plugin=PLUGIN)
    assert loose_info.mode == "safety (not a git repo)"
    assert loose_info.branch == "none"

    root = repository(
        tmp_path / "repo",
        {
            "AGENTS.md": "Load `ratchet:method`.\n",
            "docs/process/binding.md": f"# B\n- Ratchet plugin: 0.0.1 at {'0' * 40}\n",
            "docs/disputes/0001-x.md": "# 0001: X\n\n- Status: open\n",
            "quality/owed.toml": "[broken\n",
            "quality/thresholds.toml": "[ceilings.loop]\nseconds = 90\n",
            ".scratch/f/issues/01-t.md": "# T\n\nStatus: ready-for-agent\n",
        },
    )
    git(root, "remote", "add", "origin", "https://example.invalid/repo.git")
    write(root, "dirty.txt", "dirty\n")

    def fake_gh(args: Sequence[str]) -> str | None:
        if args[0] == "pr":
            return json.dumps([{"number": 7, "url": "https://x/7", "isDraft": False}])
        if args[0] == "run":
            return json.dumps([{"status": "completed", "conclusion": "success"}])
        return json.dumps([{"number": 1, "title": "One", "body": "", "labels": []}])

    info = status.collect(root, plugin=PLUGIN, gh=fake_gh)
    assert info.mode == "method"
    assert info.dirty is True
    assert info.upgrade_available is True
    assert info.open_disputes == 1
    assert info.owed_problems == 1
    assert info.ready_tickets == 1
    assert info.ticket_source == "tracker"

    rendered = status.render_text(info)
    assert "upgrade available:" in rendered
    assert "1 open (0001)" in rendered
    assert "ledger error(s)" in rendered
    assert "(dirty)" in rendered

    write(root, "quality/owed.toml", "")
    (root / "docs/disputes/0001-x.md").unlink()
    commit(root, "chore: clean")

    monkeypatch.setattr(status.preflight, "run_gh", lambda *_a, **_kw: None)
    assert status.main(["status.py", "--root", str(root), "--plugin", str(PLUGIN)]) == 0
    out = capsys.readouterr().out
    assert "0 open" in out

    assert (
        status.main(
            ["status.py", "--root", str(root), "--plugin", str(PLUGIN), "--offline", "--json"]
        )
        == 0
    )
    payload = json.loads(capsys.readouterr().out)
    assert payload["pr_status"] == "offline"
    assert payload["mode"] == "method"
