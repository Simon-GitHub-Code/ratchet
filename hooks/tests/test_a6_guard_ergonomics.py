from __future__ import annotations

from typing import TYPE_CHECKING

from ratchet_guards import hook
from ratchet_guards.manifest import MANIFEST_PATH, parse
from tests.repos import branch, commit, git, repository, write
from tests.support import (
    MANIFEST_TEXT,
    UNGUARDED,
    FakeRepo,
    make_guard,
    rules,
)
from tests.test_default_ref import decision

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def test_rebase_targeting_feature_branch_is_allowed_from_main() -> None:
    on_main = make_guard(FakeRepo(branch="main"))
    assert rules("git rebase --onto main old feature/x", on_main) == []
    assert rules("git rebase main feature/x", on_main) == []
    assert rules("git rebase origin/main", on_main) == ["default-ref"]
    assert rules("git rebase --onto main old HEAD", on_main) == ["default-ref"]
    assert rules("git rebase --onto old main", on_main) == ["default-ref"]


def test_lease_push_rules_with_fake_repo() -> None:
    clean = make_guard(FakeRepo(branch="feat/work", guard_paths=()))
    assert rules("git push --force-with-lease origin feat/work", clean) == []
    assert rules("git push --force-if-includes origin feat/work", clean) == []
    assert rules("git push --force-with-lease=feat/work:abc origin feat/work", clean) == []
    assert rules("git push -f origin feat/work", clean) == ["force-push"]
    assert rules("git push --force origin feat/work", clean) == ["force-push"]
    assert rules("git push origin +feat/work", clean) == ["force-push"]
    assert rules("git push --force-with-lease origin main", clean) == ["force-push", "push-main"]
    assert rules("git push --force-with-lease", clean, cwd=UNGUARDED) == ["force-push"]

    dirty = make_guard(FakeRepo(branch="feat/work", guard_paths=("justfile",)))
    assert rules("git push --force-with-lease origin feat/work", dirty) == ["force-push"]

    on_main = make_guard(FakeRepo(branch="main", guard_paths=()))
    assert rules("git push --force-with-lease origin feat/work", on_main) == ["force-push"]


def test_lease_push_real_repo_and_fail_closed_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = repository(
        tmp_path / "repo",
        {
            MANIFEST_PATH: MANIFEST_TEXT,
            "justfile": "check:\n    true\n",
            "src/app.py": "x = 1\n",
        },
    )
    branch(root, "feat/clean")
    write(root, "src/app.py", "x = 2\n")
    commit(root, "feat: update app")
    assert (
        decision(root, "Bash", {"command": "git push --force-with-lease origin feat/clean"}) == ""
    )
    assert decision(root, "Bash", {"command": "git push -f origin feat/clean"}) == "deny"

    write(root, "justfile", "check:\n    false\n")
    commit(root, "chore: touch guard path")
    assert (
        decision(root, "Bash", {"command": "git push --force-with-lease origin feat/clean"})
        == "deny"
    )

    state = hook.GitRepoState()
    manifest = parse(MANIFEST_TEXT)
    assert state.branch_guard_paths(root, manifest) == ("justfile",)

    monkeypatch.setattr(hook, "_git", lambda *_a, **_k: "abc123")
    monkeypatch.setattr(hook, "_output", lambda *_a, **_k: None)
    assert state.branch_guard_paths(root, manifest) is None

    monkeypatch.setattr(hook, "_git", lambda *_a, **_k: None)
    assert state.branch_guard_paths(root, manifest) is None

    git(root, "switch", "-q", "main")
    assert decision(root, "Bash", {"command": "git rebase --onto main HEAD~0 feat/clean"}) == ""
