import json
from pathlib import Path

import pytest

import dispute

PLUGIN = Path(__file__).resolve().parents[2]
SKILLS = PLUGIN / "skills"

OPEN_DISPUTE = (
    "# 0001: Coverage gate misfires on generated files\n\n"
    "- Status: open\n"
    "- Raised by: implement on feature/1-gen\n"
    "- Date: 2026-04-01\n\n"
    "## Gate\n"
    "Statement coverage, `just coverage`, `quality/thresholds.toml`.\n\n"
    "## Exact failure\n"
    "coverage 94% < 100%\n"
)

CLOSED_DISPUTE = (
    "# 0002: Lint limit\n\n"
    "- Status: rejected\n"
    "- Raised by: implement on feature/2-lint\n"
    "- Date: 2026-04-02\n\n"
    "## Gate\n\n"
    "## Resolution\n\n"
    "- Outcome: rejected\n"
    "- Decided: 2026-04-03\n\n"
    "Keep the limit.\n"
)


def test_dispute_skill_runs_dispute_script_and_ends_with_route() -> None:
    text = (SKILLS / "dispute/SKILL.md").read_text(encoding="utf-8")
    assert "disable-model-invocation: true" in text
    assert 'scripts/dispute.py" --root .' in text
    assert 'scripts/route.py" --root .' in text


def test_list_find_and_parse_disputes(tmp_path: Path) -> None:
    assert dispute.list_disputes(tmp_path) == []
    assert dispute.find_dispute(tmp_path, "1") is None

    folder = tmp_path / "docs/disputes"
    folder.mkdir(parents=True)
    first = folder / "0001-gen-coverage.md"
    first.write_text(OPEN_DISPUTE, encoding="utf-8")
    second = folder / "0002-lint-limit.md"
    second.write_text(CLOSED_DISPUTE, encoding="utf-8")
    bare = folder / "note.md"
    bare.write_text("no headers here\n", encoding="utf-8")
    (folder / "0003-link.md").symlink_to(first)
    (folder / "subdir.md").mkdir()

    all_items = dispute.list_disputes(tmp_path, status="all")
    assert [item.dispute_id for item in all_items] == ["0001", "0002", "note"]
    assert all_items[0].gate.startswith("Statement coverage")
    assert all_items[1].gate == ""
    assert all_items[2].status == "unknown"

    open_items = dispute.list_disputes(tmp_path, status="open")
    assert [item.dispute_id for item in open_items] == ["0001"]

    for ref in (
        "1",
        "#0001",
        "0001-gen-coverage",
        "0001-gen-coverage.md",
        "docs/disputes/0001-gen-coverage.md",
    ):
        found = dispute.find_dispute(tmp_path, ref)
        assert found is not None
        assert found[0].dispute_id == "0001"
    assert dispute.find_dispute(tmp_path, "9999") is None


def test_resolve_dispute_validation_and_updates(tmp_path: Path) -> None:
    folder = tmp_path / "docs/disputes"
    folder.mkdir(parents=True)
    first = folder / "0001-gen-coverage.md"
    first.write_text(OPEN_DISPUTE, encoding="utf-8")
    second = folder / "0002-lint-limit.md"
    second.write_text(CLOSED_DISPUTE, encoding="utf-8")
    bare = folder / "0003-bare.md"
    bare.write_text("", encoding="utf-8")

    bad_outcome, err = dispute.resolve_dispute(tmp_path, "1", dispute.Resolution("maybe", "reason"))
    assert bad_outcome is None
    assert "invalid outcome" in err

    empty_res, err = dispute.resolve_dispute(tmp_path, "1", dispute.Resolution("upheld", "   "))
    assert empty_res is None
    assert "must not be empty" in err

    missing, err = dispute.resolve_dispute(tmp_path, "99", dispute.Resolution("upheld", "ok"))
    assert missing is None
    assert "not found" in err

    already, err = dispute.resolve_dispute(tmp_path, "2", dispute.Resolution("upheld", "reopen"))
    assert already is None
    assert "already 'rejected'" in err

    resolved, err = dispute.resolve_dispute(
        tmp_path,
        "1",
        dispute.Resolution(
            "upheld",
            "Exclude generated files in coverage config.",
            link="docs/adr/0010-gen.md",
            decided="2026-04-05",
        ),
    )
    assert err == ""
    assert resolved is not None
    assert resolved.status == "upheld"
    updated_text = first.read_text(encoding="utf-8")
    assert "- Status: upheld" in updated_text
    assert "## Resolution" in updated_text
    assert "- Link: docs/adr/0010-gen.md" in updated_text
    assert "- Decided: 2026-04-05" in updated_text

    forced, err = dispute.resolve_dispute(
        tmp_path,
        "2",
        dispute.Resolution("upheld", "Updated decision.", decided="2026-04-06", force=True),
    )
    assert err == ""
    assert forced is not None
    assert forced.status == "upheld"
    assert "Updated decision." in second.read_text(encoding="utf-8")

    no_status, err = dispute.resolve_dispute(
        tmp_path,
        "3",
        dispute.Resolution("rejected", "Not valid.", decided="2026-04-06", force=True),
    )
    assert err == ""
    assert no_status is not None
    assert no_status.status == "rejected"
    assert "- Status: rejected" in bare.read_text(encoding="utf-8")


def test_dispute_cli_commands_text_and_json(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert dispute.main(["dispute.py", "--root", str(tmp_path)]) == 0
    assert "0 open, 0 closed (0 total)" in capsys.readouterr().out

    folder = tmp_path / "docs/disputes"
    folder.mkdir(parents=True)
    (folder / "0001-gen.md").write_text(OPEN_DISPUTE, encoding="utf-8")
    (folder / "0002-lint.md").write_text(CLOSED_DISPUTE, encoding="utf-8")

    assert dispute.main(["dispute.py", "--root", str(tmp_path), "list"]) == 0
    out = capsys.readouterr().out
    assert "1 open, 1 closed (2 total)" in out
    assert "0001" in out
    assert "0002" not in out

    assert dispute.main(["dispute.py", "--root", str(tmp_path), "--json", "list", "--all"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["counts"] == {"open": 1, "closed": 1, "total": 2}
    assert len(payload["disputes"]) == 2

    assert dispute.main(["dispute.py", "--root", str(tmp_path), "show", "1"]) == 0
    assert "Coverage gate misfires" in capsys.readouterr().out

    assert dispute.main(["dispute.py", "--root", str(tmp_path), "--json", "show", "1"]) == 0
    shown = json.loads(capsys.readouterr().out)
    assert shown["id"] == "0001"
    assert "body" in shown

    assert dispute.main(["dispute.py", "--root", str(tmp_path), "show", "99"]) == 1
    assert "not found" in capsys.readouterr().err

    assert (
        dispute.main(
            [
                "dispute.py",
                "--root",
                str(tmp_path),
                "resolve",
                "1",
                "--outcome",
                "rejected",
                "--resolution",
                "Fix code instead.",
            ]
        )
        == 0
    )
    assert "resolved 0001" in capsys.readouterr().out

    assert (
        dispute.main(
            [
                "dispute.py",
                "--root",
                str(tmp_path),
                "--json",
                "resolve",
                "1",
                "--outcome",
                "upheld",
                "--resolution",
                "Changed mind.",
                "--force",
            ]
        )
        == 0
    )
    res_json = json.loads(capsys.readouterr().out)
    assert res_json["status"] == "upheld"

    assert (
        dispute.main(
            [
                "dispute.py",
                "--root",
                str(tmp_path),
                "resolve",
                "99",
                "--outcome",
                "upheld",
                "--resolution",
                "nope",
            ]
        )
        == 1
    )
    assert "not found" in capsys.readouterr().err
