from __future__ import annotations

import argparse
import io
import sys
from typing import TYPE_CHECKING

import pytest

import mutation_plan
import staged_router
from tests.repos import git, repository, write

if TYPE_CHECKING:
    from pathlib import Path


def test_staged_router_list_check_and_exec(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(tmp_path / "repo", {"src/a.py": "x = 1\n", "docs/readme.md": "# Hi\n"})
    assert staged_router.staged_files(root) == []

    write(root, "src/a.py", "x = 2\n")
    write(root, "src/b.py", "y = 1\n")
    write(root, "docs/readme.md", "# Bye\n")
    git(root, "add", "src/a.py", "src/b.py", "docs/readme.md")

    assert staged_router.main(["staged_router.py", "--root", str(root), "--glob", "src/*.py"]) == 0
    assert capsys.readouterr().out == "src/a.py\nsrc/b.py\n"

    assert (
        staged_router.main(
            [
                "staged_router.py",
                "--root",
                str(root),
                "--glob",
                "src/*.py",
                "--exclude",
                "src/b.py",
                "-0",
            ]
        )
        == 0
    )
    assert capsys.readouterr().out == "src/a.py\0"

    assert (
        staged_router.main(["staged_router.py", "--root", str(root), "--glob", "*.rs", "--check"])
        == 1
    )
    assert (
        staged_router.main(
            ["staged_router.py", "--root", str(root), "--glob", "src/*.py", "--check"]
        )
        == 0
    )
    assert staged_router.main(["staged_router.py", "--root", str(root), "--glob", "*.rs"]) == 0
    assert capsys.readouterr().out == ""

    assert (
        staged_router.main(
            [
                "staged_router.py",
                "--root",
                str(root),
                "--glob",
                "*.rs",
                "--",
                sys.executable,
                "-c",
                "raise SystemExit(1)",
            ]
        )
        == 0
    )

    marker = tmp_path / "ran.txt"
    assert (
        staged_router.main(
            [
                "staged_router.py",
                "--root",
                str(root),
                "--files",
                "src/a.py",
                "src/b.py",
                "--",
                sys.executable,
                "-c",
                "import pathlib, sys; pathlib.Path(sys.argv[1]).write_text(','.join(sys.argv[2:]))",
                str(marker),
                "{files}",
            ]
        )
        == 0
    )
    assert marker.read_text(encoding="utf-8") == "src/a.py,src/b.py"

    marker2 = tmp_path / "ran2.txt"
    assert (
        staged_router.main(
            [
                "staged_router.py",
                "--root",
                str(root),
                "--files",
                "src/a.py",
                "--append",
                "--",
                sys.executable,
                "-c",
                "import pathlib, sys; pathlib.Path(sys.argv[1]).write_text(','.join(sys.argv[2:]))",
                str(marker2),
            ]
        )
        == 0
    )
    assert marker2.read_text(encoding="utf-8") == "src/a.py"

    assert staged_router.build_command(["echo", "ok"], ["src/a.py"], append=False) == ["echo", "ok"]


def test_mutation_plan_normalize_shard_and_formats(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(argparse.ArgumentTypeError):
        mutation_plan.parse_shard("bad")
    with pytest.raises(argparse.ArgumentTypeError):
        mutation_plan.parse_shard("3/2")
    assert mutation_plan.parse_shard("2/4") == (2, 4)

    planned = mutation_plan.normalize_items(
        [
            "",
            "src/a.rs:10-12",
            "src/a.rs:13-15",
            "src/a.rs:25-20",
            "src/b.rs",
            "src/b.rs:1-3",
            "src/skip.rs:1-2",
            "docs/readme.md",
        ],
        includes=["src/*.rs"],
        excludes=["src/skip.rs"],
    )
    assert planned == ["src/a.rs:10-15", "src/a.rs:20-25", "src/b.rs"]

    assert (
        mutation_plan.main(
            [
                "mutation_plan.py",
                "--shard",
                "1/2",
                "--format",
                "csv",
                "src/a.rs:10-12",
                "src/b.rs:5-6",
                "src/c.rs:1-2",
            ]
        )
        == 0
    )
    assert capsys.readouterr().out == "src/a.rs:10-12,src/c.rs:1-2\n"

    inp = tmp_path / "ranges.txt"
    inp.write_text("src/a.rs:10-11\nsrc/b.rs\n", encoding="utf-8")
    assert mutation_plan.main(["mutation_plan.py", "--input", str(inp), "--format", "diff"]) == 0
    diff_out = capsys.readouterr().out
    assert "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,0 +10,2 @@\n+\n+\n" in diff_out
    assert "--- a/src/b.rs\n+++ b/src/b.rs\n@@ -1,0 +1,1000000 @@\n+\n" in diff_out

    monkeypatch.setattr(sys, "stdin", io.StringIO("src/a.rs:1-2\n"))
    assert mutation_plan.main(["mutation_plan.py", "--shard", "2/2"]) == 0
    assert capsys.readouterr().out == ""

    monkeypatch.setattr(sys, "stdin", io.StringIO("src/a.rs:1-2\n"))
    assert mutation_plan.main(["mutation_plan.py"]) == 0
    assert capsys.readouterr().out == "src/a.rs:1-2\n"


def test_mutation_plan_cost_weighted_lpt_sharding_and_weight_sources(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    for bad in ("noequals", "=5", "a=bad", "a=0", "a=-3", "a=inf"):
        with pytest.raises(argparse.ArgumentTypeError):
            mutation_plan.parse_weight_spec(bad)
    assert mutation_plan.parse_weight_spec("src/a.rs=42.5") == ("src/a.rs", 42.5)

    empty_w = tmp_path / "empty.json"
    empty_w.write_text("  \n", encoding="utf-8")
    assert mutation_plan.load_weights(empty_w) == {}

    json_w = tmp_path / "weights.json"
    json_w.write_text(
        '{"src/heavy.rs": 300, "src/b.rs": 100, "src/c.rs": 100, "src/d.rs": 100,'
        ' "bad_bool": true, "bad_zero": 0, "": 5}\n',
        encoding="utf-8",
    )
    loaded_json = mutation_plan.load_weights(json_w)
    assert loaded_json == {
        "src/heavy.rs": 300.0,
        "src/b.rs": 100.0,
        "src/c.rs": 100.0,
        "src/d.rs": 100.0,
    }

    jsonl_w = tmp_path / "weights.jsonl"
    jsonl_w.write_text(
        "not-json\n"
        "\n"
        "[1, 2]\n"
        '{"path": "src/a.rs", "seconds": 10}\n'
        '{"path": "src/a.rs", "seconds": 20}\n'
        '{"target": "src/b.rs", "mutants": 5}\n'
        '{"key": "src/c.rs:1-10", "cost": 8.5}\n'
        '{"path": "src/ignored.rs", "seconds": -2}\n',
        encoding="utf-8",
    )
    assert mutation_plan.load_weights(jsonl_w) == {
        "src/a.rs": 15.0,
        "src/b.rs": 5.0,
        "src/c.rs:1-10": 8.5,
    }

    items = ["src/b.rs", "src/c.rs", "src/d.rs", "src/heavy.rs"]
    shard1 = mutation_plan.shard_weighted(items, 1, 2, weights=loaded_json)
    shard2 = mutation_plan.shard_weighted(items, 2, 2, weights=loaded_json)
    assert shard1 == ["src/heavy.rs"]
    assert shard2 == ["src/b.rs", "src/c.rs", "src/d.rs"]

    (tmp_path / "src").mkdir()
    (tmp_path / "src/big.rs").write_text("x\n" * 40, encoding="utf-8")
    (tmp_path / "src/small.rs").write_text("y\n" * 5, encoding="utf-8")
    assert mutation_plan.item_cost("src/a.rs:10-19", {"src/a.rs:10-19": 99.0}) == 99.0
    assert mutation_plan.item_cost("src/a.rs:10-19", {"src/a.rs": 50.0}) == 50.0
    assert mutation_plan.item_cost("src/a.rs:10-19", {}) == 10.0
    assert mutation_plan.item_cost("src/big.rs", {}, root=tmp_path) == 40.0
    assert mutation_plan.item_cost("src/missing.rs", {}, root=tmp_path) == 1.0

    assert (
        mutation_plan.main(
            [
                "mutation_plan.py",
                "--shard",
                "1/2",
                "--weights",
                str(json_w),
                "--weight",
                "src/heavy.rs=350",
                "src/b.rs",
                "src/c.rs",
                "src/d.rs",
                "src/heavy.rs",
            ]
        )
        == 0
    )
    assert capsys.readouterr().out == "src/heavy.rs\n"

    assert (
        mutation_plan.main(
            [
                "mutation_plan.py",
                "--shard",
                "2/2",
                "--balance",
                "--root",
                str(tmp_path),
                "src/big.rs",
                "src/small.rs",
                "src/tiny.rs:1-3",
            ]
        )
        == 0
    )
    assert capsys.readouterr().out == "src/small.rs\nsrc/tiny.rs:1-3\n"
