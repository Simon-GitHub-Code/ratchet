from __future__ import annotations

import json
from typing import TYPE_CHECKING

import ratchet_run
import universe
from tests.repos import commit, repository, write

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def test_universe_accounts_for_all_declaration_sources_and_catches_dark_matter(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = repository(
        tmp_path / "uni",
        {
            "src/core/engine.py": "VALUE = 1\n",
            "pkg/api/handler.ts": "export const ok = true;\n",
            "mod/worker.rs": "pub fn run() {}\n",
            "crates/svc/lib.rs": "pub fn serve() {}\n",
            "generated/schema.py": "SCHEMA = 1\n",
            "legacy/old.py": "OLD = 1\n",
            "tests/test_engine.py": "def test_ok():\n    assert True\n",
            "custom_tests/check.py": "assert True\n",
            "README.md": "# Repo\n",
            "docs/process/binding.md": (
                "# Binding\n\n## Architecture\n\n"
                "| Part | Path | May depend on |\n"
                "| --- | --- | --- |\n"
                "| svc | `crates/svc/**` | nothing |\n\n"
                "## Test paths\n\n"
                "- Tests: `custom_tests/**`\n"
                "- Generated: none: none yet\n"
            ),
            "quality/thresholds.toml": (
                '[python.coverage.core]\npaths = ["src/core/**"]\nabsolute = true\n'
            ),
            "guards/manifest.toml": (
                '[[group]]\nname = "manifest"\nreason = "r"\npaths = ["guards/**"]\n\n'
                "[universe]\n"
                'paths = ["pkg/api/**"]\n\n'
                "[[universe.excluded]]\n"
                'path = "generated/**"\n'
                'reason = "generated code owned by schema compiler"\n'
            ),
            "ratchet.toml": (
                "[[architecture.part]]\n"
                'name = "worker"\n'
                'path = "mod/**"\n\n'
                "[coverage.extra]\n"
                'paths = ["extra/**"]\n\n'
                "[universe]\n"
                "[[universe.group]]\n"
                'name = "tools"\n'
                'paths = ["tools/**"]\n\n'
                "[[universe.exclude_paths]]\n"
                'pattern = "legacy/**"\n'
                'reason = "frozen legacy module scheduled for removal"\n'
            ),
        },
    )

    assert universe.main(["universe.py", "--root", str(repo)]) == 0
    out = capsys.readouterr().out
    assert "universe: ok (6 product file(s): 4 accounted, 2 excluded)" in out

    assert universe.main(["universe.py", "--root", str(repo), "--json"]) == 0
    report = json.loads(capsys.readouterr().out)
    assert report["ok"] is True
    assert report["unaccounted"] == []
    assert len(report["accounted"]) == 4
    assert len(report["excluded"]) == 2

    write(repo, "orphan/dark_matter.py", "SECRET = 42\n")
    commit(repo, "feat: add unaccounted file")
    assert universe.main(["universe.py", "--root", str(repo)]) == 1
    err = capsys.readouterr().err
    assert "unaccounted product file: orphan/dark_matter.py" in err


def test_universe_rejects_invalid_exclusions_malformed_configs_and_non_git(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    plain = tmp_path / "plain"
    plain.mkdir()
    assert universe.main(["universe.py", "--root", str(plain)]) == 2
    assert "not a git repository" in capsys.readouterr().err
    assert universe.main(["universe.py", "--root", str(plain), "--json"]) == 2
    assert json.loads(capsys.readouterr().out)["ok"] is False

    minimal = repository(
        tmp_path / "minimal",
        {
            "src/app.py": "X = 1\n",
            "docs/helper.py": "DOC = 1\n",
            "quality/thresholds.toml": '[python.coverage.core]\npaths = ["src/**"]\n',
        },
    )
    assert universe.main(["universe.py", "--root", str(minimal)]) == 0
    capsys.readouterr()

    repo = repository(
        tmp_path / "bad-config",
        {
            "src/app.py": "X = 1\n",
            "guards/manifest.toml": ('[universe]\nexcluded = "not-a-list"\n'),
            "ratchet.toml": (
                "[architecture]\n"
                'part = ["not-a-table", {name = "empty", paths = []}]\n'
                "[coverage]\n"
                'bad = "not-a-table"\n'
                "[coverage.empty]\n"
                "paths = []\n"
                "[universe]\n"
                'group = ["not-a-table", {name = "empty", paths = []}]\n'
                'excluded = ["not-a-table", {path = "**", reason = "broad"}, '
                '{path = "src/**", reason = "   "}]\n'
            ),
        },
    )
    assert universe.main(["universe.py", "--root", str(repo)]) == 1
    err = capsys.readouterr().err
    assert "config error:" in err
    assert "requires a non-empty reason" in err
    assert "overly broad" in err

    broken = repository(
        tmp_path / "broken-toml",
        {
            "src/app.py": "X = 1\n",
            "guards/manifest.toml": "[[bad\n",
            "quality/thresholds.toml": "[[bad\n",
            "ratchet.toml": "[[bad\n",
        },
    )
    assert universe.main(["universe.py", "--root", str(broken)]) == 1
    err = capsys.readouterr().err
    assert "manifest.toml" in err
    assert "thresholds.toml" in err
    assert "ratchet.toml" in err

    empty_thresholds = repository(
        tmp_path / "empty-cov",
        {
            "src/app.py": "X = 1\n",
            "quality/thresholds.toml": "[python.coverage.empty]\npaths = []\n",
            "guards/manifest.toml": '[[group]]\nname = "g"\nreason = "r"\npaths = ["x"]\n',
            "ratchet.toml": "[architecture]\npart = 123\n[universe]\npaths = 123\n",
        },
    )
    assert universe.main(["universe.py", "--root", str(empty_thresholds)]) == 1
    capsys.readouterr()

    decl = universe.Declarations()
    assert universe._parse_universe_table("not-a-dict", source="x", decl=decl) is None  # noqa: SLF001 # -- direct defensive branch check
    assert universe._load_ratchet_parts("not-a-dict", decl) is None  # noqa: SLF001 # -- direct defensive branch check
    assert universe._load_ratchet_coverage("not-a-dict", decl) is None  # noqa: SLF001 # -- direct defensive branch check
    assert universe._string_list(123) == []  # noqa: SLF001 # -- direct defensive branch check


def test_ratchet_run_lists_universe_and_holdout(capsys: pytest.CaptureFixture[str]) -> None:
    assert ratchet_run.main(["ratchet_run.py", "--list"]) == 0
    listed = {line.split()[0] for line in capsys.readouterr().out.splitlines()}
    assert {"holdout", "universe"} <= listed
