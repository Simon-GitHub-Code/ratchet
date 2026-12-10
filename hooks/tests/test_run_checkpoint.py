from __future__ import annotations

import json
from typing import TYPE_CHECKING

import run_checkpoint

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def test_ticket_key_sanitizes_numbers_paths_and_empty_refs() -> None:
    assert run_checkpoint.ticket_key("#593") == "593"
    assert run_checkpoint.ticket_key("42") == "42"
    assert (
        run_checkpoint.ticket_key(".scratch/list/issues/01-save-a-link.md")
        == "scratch-list-issues-01-save-a-link"
    )
    assert run_checkpoint.ticket_key("///...") == "ticket"


def test_save_load_and_clear_checkpoints_atomically(tmp_path: Path) -> None:
    assert run_checkpoint.load(tmp_path, "#593") is None
    assert run_checkpoint.clear(tmp_path, "#593") is False

    written = run_checkpoint.save(
        tmp_path, "#593", {"stage": "implement", "stages": {"spec": {"slug": "x"}}}
    )
    assert written == tmp_path / ".ratchet" / "runs" / "593.json"
    assert (tmp_path / ".ratchet" / ".gitignore").read_text(encoding="utf-8") == "*\n"

    loaded = run_checkpoint.load(tmp_path, "#593")
    assert loaded is not None
    assert loaded["schema"] == run_checkpoint.SCHEMA
    assert loaded["ref"] == "#593"
    assert loaded["stage"] == "implement"
    assert "updatedAt" in loaded

    assert run_checkpoint.clear(tmp_path, "#593") is True
    assert run_checkpoint.load(tmp_path, "#593") is None


def test_load_rejects_corrupt_non_dict_or_wrong_schema_checkpoints(tmp_path: Path) -> None:
    path = run_checkpoint.checkpoint_path(tmp_path, "7")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("{not-json", encoding="utf-8")
    assert run_checkpoint.load(tmp_path, "7") is None

    path.write_text(json.dumps(["not", "a", "dict"]), encoding="utf-8")
    assert run_checkpoint.load(tmp_path, "7") is None

    path.write_text(json.dumps({"schema": 999, "stage": "spec"}), encoding="utf-8")
    assert run_checkpoint.load(tmp_path, "7") is None


def test_cli_path_show_and_clear(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert run_checkpoint.main(["path", "#593", "--root", str(tmp_path)]) == 0
    assert capsys.readouterr().out.strip().endswith(".ratchet/runs/593.json")

    assert run_checkpoint.main(["show", "#593", "--root", str(tmp_path)]) == 1
    assert run_checkpoint.main(["clear", "#593", "--root", str(tmp_path)]) == 0
    assert capsys.readouterr().out.strip() == "none"

    run_checkpoint.save(tmp_path, "#593", {"stage": "spec", "stages": {}})
    assert run_checkpoint.main(["show", "#593", "--root", str(tmp_path)]) == 0
    shown = json.loads(capsys.readouterr().out)
    assert shown["stage"] == "spec"

    assert run_checkpoint.main(["clear", "#593", "--root", str(tmp_path)]) == 0
    assert capsys.readouterr().out.strip() == "cleared"
