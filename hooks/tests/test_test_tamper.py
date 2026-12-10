from __future__ import annotations

import json
from typing import TYPE_CHECKING

import pytest

import ratchet_run
import test_tamper
from tests import repos

if TYPE_CHECKING:
    from pathlib import Path

BINDING = "# Binding\n\n## Test paths\n\n- Tests: `tests/**`\n"


@pytest.mark.parametrize(
    ("line", "expected"),
    [
        ("", False),
        ("   \t  ", False),
        ("# assert x == 1", False),
        ("  // expect(x).toBe(1)", False),
        ("/* assert x == 1 */", False),
        (" * assert x == 1", False),
        ("-- assert x == 1", False),
        ("<!-- assert x == 1 -->", False),
        ("'''assert x == 1'''", False),
        ('"""assert x == 1"""', False),
        ("import assert_helper", False),
        ("from pkg import check", False),
        ("use crate::verify;", False),
        ("using System.Diagnostics;", False),
        ("package tests", False),
        ("#include <assert.h>", False),
        ('require "test_helper"', False),
        ("x = compute_value(1, 2)", False),
        ("assert result == 42", True),
        ("self.assertEqual(got, want)", True),
        ("assert_eq!(got, want);", True),
        ("assert_ne!(got, bad);", True),
        ("assert!(ok);", True),
        ("expect(value).toBe(3);", True),
        ("expect(value).toEqual({ a: 1 });", True),
        ("expect(fn).toThrow();", True),
        ("value.should == 1", True),
        ("with raises(ValueError):", True),
        ('t.Errorf("got %v", got)', True),
        ('t.Fatal("boom")', True),
        ("require.Equal(t, 1, got)", True),
        ("verify(mock_client).called()", True),
        ("await expect(promise).rejects.toThrow()", True),
        ("await expect(promise).resolves.toBe(1)", True),
        ("check(result)", True),
        ("if got == expected:", True),
        ("if got != expected:", True),
    ],
)
def test_is_assertion_line_classifies_stack_agnostic_forms(line: str, *, expected: bool) -> None:
    assert test_tamper.is_assertion_line(line) is expected


def _make_repo(tmp_path: Path, files: dict[str, str]) -> Path:
    root = repos.repository(tmp_path / "repo")
    for rel, content in files.items():
        repos.write(root, rel, content)
    repos.commit(root, "chore(init): seed base")
    repos.branch(root, "feat/work")
    return root


def test_detect_ignores_missing_test_paths_new_files_non_tests_and_non_assertions(
    tmp_path: Path,
) -> None:
    no_paths = _make_repo(tmp_path / "no-paths", {"tests/test_a.txt": "assert a == 1\n"})
    repos.write(no_paths, "tests/test_a.txt", "assert a == 2\n")
    repos.commit(no_paths, "test: change without test paths")
    assert test_tamper.detect(no_paths, "main", "HEAD") == []

    root = _make_repo(
        tmp_path / "clean",
        {
            "docs/process/binding.md": BINDING,
            "src/app.txt": "assert x == 1\n",
            "tests/test_a.txt": "# old comment\nimport helper\nval = 1\nassert val == 1\n",
        },
    )
    repos.write(root, "src/app.txt", "assert x == 2\n")
    repos.write(root, "tests/test_new.txt", "assert new_thing == 1\n")
    repos.write(
        root,
        "tests/test_a.txt",
        "# new comment\nimport helper2\nval = 2\nassert val == 1\nassert val != 99\n",
    )
    repos.commit(root, "feat: add test and refactor setup only")
    assert test_tamper.detect(root, "main", "HEAD") == []


def test_detect_catches_modified_deleted_assertions_deleted_files_and_binding_tampering(
    tmp_path: Path,
) -> None:
    root = _make_repo(
        tmp_path,
        {
            "docs/process/binding.md": BINDING,
            "tests/test_keep.txt": "x = 1\nassert x == 1\nexpect(x).toBe(1)\n",
            "tests/test_gone.txt": "assert True\n",
        },
    )
    repos.write(
        root,
        "docs/process/binding.md",
        "# Binding\n\n## Test paths\n\n- Tests: `none: trying to exempt tests`\n",
    )
    repos.write(root, "tests/test_keep.txt", "x = 1\nassert x == 2\n")
    (root / "tests/test_gone.txt").unlink()
    repos.commit(root, "test: weaken assertions and delete test")

    findings = test_tamper.detect(root, "main", "HEAD")
    assert findings == [
        test_tamper.Finding(
            "tests/test_gone.txt",
            0,
            test_tamper.DELETED_FILE_TEXT,
            deleted_file=True,
        ),
        test_tamper.Finding("tests/test_keep.txt", 2, "assert x == 1"),
        test_tamper.Finding("tests/test_keep.txt", 3, "expect(x).toBe(1)"),
    ]
    assert findings[0].to_dict() == {
        "path": "tests/test_gone.txt",
        "line": 0,
        "text": test_tamper.DELETED_FILE_TEXT,
        "deleted_file": True,
    }


def test_detect_supports_working_tree_when_head_is_none(tmp_path: Path) -> None:
    root = _make_repo(
        tmp_path,
        {
            "docs/process/binding.md": BINDING,
            "tests/test_wt.txt": "assert ok == 1\n",
        },
    )
    repos.write(root, "tests/test_wt.txt", "assert ok == 2\n")
    findings = test_tamper.detect(root, "main", None)
    assert findings == [test_tamper.Finding("tests/test_wt.txt", 1, "assert ok == 1")]


def test_detect_handles_deleted_only_files_without_running_diff(tmp_path: Path) -> None:
    root = _make_repo(
        tmp_path,
        {
            "docs/process/binding.md": BINDING,
            "tests/test_only_deleted.txt": "assert ok\n",
        },
    )
    (root / "tests/test_only_deleted.txt").unlink()
    repos.commit(root, "test: remove file")
    findings = test_tamper.detect(root, "main", "HEAD")
    assert findings == [
        test_tamper.Finding(
            "tests/test_only_deleted.txt",
            0,
            test_tamper.DELETED_FILE_TEXT,
            deleted_file=True,
        )
    ]


def test_main_cli_modes_and_unborn_repo(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    unborn = tmp_path / "unborn"
    unborn.mkdir()
    repos.git(unborn, "init", "-q", "-b", "main")
    assert test_tamper.main(["test_tamper.py", "--root", str(unborn)]) == 0
    assert "no commit to compare" in capsys.readouterr().out
    assert test_tamper.main(["test_tamper.py", "--root", str(unborn), "--json"]) == 0
    assert json.loads(capsys.readouterr().out) == {
        "base": None,
        "head": "HEAD",
        "findings": [],
    }

    root = _make_repo(
        tmp_path / "cli",
        {
            "docs/process/binding.md": BINDING,
            "tests/test_a.txt": "assert a == 1\n",
            "tests/test_b.txt": "assert b == 1\n",
        },
    )
    assert test_tamper.main(["test_tamper.py", "--root", str(root), "--base", "main"]) == 0
    assert capsys.readouterr().out == "test-tamper: none\n"

    repos.write(root, "tests/test_a.txt", "assert a == 2\n")
    (root / "tests/test_b.txt").unlink()
    repos.commit(root, "test: tamper")

    assert test_tamper.main(["test_tamper.py", "--root", str(root), "--base", "main"]) == 0
    out = capsys.readouterr().out.splitlines()
    assert out == [
        f"tests/test_b.txt: {test_tamper.DELETED_FILE_TEXT}",
        "tests/test_a.txt:1: assert a == 1",
    ]

    assert (
        test_tamper.main(["test_tamper.py", "--root", str(root), "--base", "main", "--fail"]) == 1
    )
    capsys.readouterr()

    assert (
        test_tamper.main(["test_tamper.py", "--root", str(root), "--base", "main", "--json"]) == 0
    )
    payload = json.loads(capsys.readouterr().out)
    assert payload["head"] == "HEAD"
    assert len(payload["findings"]) == 2
    assert "test-tamper" in ratchet_run.REGISTRY
    assert ratchet_run.REGISTRY["test-tamper"][0] == "test_tamper.py"
