from __future__ import annotations

from typing import TYPE_CHECKING

import merge_ready
import test_counts
from tests.repos import branch, commit, repository, write
from tests.test_merge_ready import BASE, FLAGS, change, judged

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def test_counts_gate_and_retirement_authority(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(
        tmp_path / "repo",
        {
            "flags.toml": FLAGS,
            "docs/adr/0001-init.md": "# ADR 0001\n\nExisting line.\n",
            "src/app.py": "x = 1\n",
        },
    )
    branch(root, "feat/retire")

    assert (
        test_counts.main(
            ["test_counts.py", "--root", str(root), "--head", "-1", "--base-count", "5"]
        )
        == 2
    )
    assert "invalid counts" in capsys.readouterr().out

    assert (
        test_counts.main(
            ["test_counts.py", "--root", str(root), "--head", "10", "--base-count", "10"]
        )
        == 0
    )
    assert "test-counts: green: 10 >= 10" in capsys.readouterr().out

    assert (
        test_counts.main(
            ["test_counts.py", "--root", str(root), "--head", "8", "--base-count", "10"]
        )
        == 1
    )
    assert "test-counts: red" in capsys.readouterr().out

    write(
        root,
        "docs/adr/0001-init.md",
        "# ADR 0001\n\nExisting line.\nOrdinary note.\nRetires: legacy web-ui\n",
    )
    assert (
        test_counts.main(
            ["test_counts.py", "--root", str(root), "--head", "8", "--base-count", "10"]
        )
        == 0
    )
    assert "authorized by retirement ADR in docs/adr/0001-init.md" in capsys.readouterr().out

    write(root, "flags.toml", FLAGS.partition("\n\n")[0] + "\n")
    assert (
        test_counts.main(
            ["test_counts.py", "--root", str(root), "--head", "8", "--base-count", "10"]
        )
        == 0
    )
    assert "authorized by retired flag in flags.toml removes lit" in capsys.readouterr().out

    write(root, "flags.toml", "[[flag]\n")
    assert test_counts.removed_flags(root, "main") == []
    (root / "flags.toml").unlink()
    assert test_counts.removed_flags(root, "main") == []

    no_flags = repository(tmp_path / "no_flags", {"src/app.py": "x = 1\n"})
    assert test_counts.removed_flags(no_flags, "HEAD") == []


def test_merge_ready_routes_retirement_adr_and_flag_test_removal_to_owner(
    tmp_path: Path,
) -> None:
    repo = repository(
        tmp_path / "m1",
        BASE
        | {
            "flags.toml": FLAGS,
            "docs/adr/0001-init.md": "# ADR 0001\n\nKeep.\n",
            "tests/test_old.py": "def test_old(): pass\n",
        },
    )
    branch(repo, "feat/retire-adr")
    change(
        repo,
        {
            "docs/adr/0001-init.md": (
                "# ADR 0001\n\nKeep.\nOrdinary note.\nRetires: legacy subsystem\n"
            ),
            "docs/adr/notes.txt": "ignored\n",
        },
    )
    found = judged(repo)
    assert any(
        line.startswith("retirement: docs/adr/0001-init.md: Retires: legacy subsystem")
        for line in found
    )

    repo2 = repository(
        tmp_path / "m2",
        BASE
        | {
            "docs/process/binding.md": BASE["docs/process/binding.md"]
            + "\n## Test paths\n\n- Tests: `tests/**`\n",
            "flags.toml": FLAGS,
            "tests/test_lit.py": "def test_lit(): pass\n",
        },
    )
    branch(repo2, "feat/retire-flag")
    change(
        repo2,
        {
            "flags.toml": FLAGS.partition("\n\n")[0] + "\n",
            "tests/test_lit.py": None,
        },
    )
    found2 = judged(repo2)
    assert any(
        line.startswith("retirement: flags.toml: retired flag(s) lit alongside test changes")
        for line in found2
    )

    repo3 = repository(
        tmp_path / "m3",
        BASE | {"flags.toml": FLAGS},
    )
    branch(repo3, "feat/bad-flags")
    change(repo3, {"flags.toml": "[[flag]\n"})
    assert not any(line.startswith("retirement:") for line in judged(repo3))

    repo4 = repository(
        tmp_path / "m4",
        BASE | {"flags.toml": FLAGS, "src/a.py": "x = 1\n"},
    )
    branch(repo4, "feat/same-flags")
    write(repo4, "flags.toml", FLAGS.replace("2999-01-01", "2998-01-01", 1))
    commit(repo4, "chore: tighten date")
    assert merge_ready.retirement_reasons(merge_ready.read(repo4, "main", "HEAD")) == []
