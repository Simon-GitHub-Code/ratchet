import subprocess
from collections.abc import Sequence
from pathlib import Path

import pytest

from ratchet_guards import committed
from tests.repos import commit, git, repository, write

ROOT = Path("/repo")


def fake_git(answers: dict[str, str | None]) -> committed.Git:
    def run(cwd: Path, args: Sequence[str]) -> str | None:
        assert cwd == ROOT
        return answers.get(" ".join(args))

    return run


def exists(ref: str) -> str:
    return f"show-ref --verify --hash {ref}"


def test_the_remote_head_names_the_default_branch() -> None:
    answers = {
        "symbolic-ref refs/remotes/origin/HEAD": "refs/remotes/origin/trunk",
        exists("refs/remotes/origin/trunk"): "abc",
    }
    assert committed.default_branch(ROOT, fake_git(answers)) == "refs/remotes/origin/trunk"


def test_a_remote_head_that_names_nothing_is_skipped() -> None:
    answers = {
        "symbolic-ref refs/remotes/origin/HEAD": "refs/remotes/origin/trunk",
        exists("refs/heads/main"): "abc",
    }
    assert committed.default_branch(ROOT, fake_git(answers)) == "refs/heads/main"


def test_fallback_refs_are_tried_in_order() -> None:
    assert committed.default_branch(ROOT, fake_git({exists("refs/heads/master"): "abc"})) == (
        "refs/heads/master"
    )
    both = {exists("refs/heads/master"): "abc", exists("refs/remotes/origin/master"): "abc"}
    assert committed.default_branch(ROOT, fake_git(both)) == "refs/remotes/origin/master"
    assert committed.default_branch(ROOT, fake_git({})) is None


def test_the_manifest_is_shown_from_the_default_branch() -> None:
    answers = {
        exists("refs/remotes/origin/main"): "abc",
        "show refs/remotes/origin/main:guards/manifest.toml": "[[group]]\n",
    }
    assert committed.committed_manifest(ROOT, fake_git(answers)) == committed.Committed(
        "[[group]]\n"
    )
    assert committed.committed_manifest(ROOT, fake_git({})) is None
    absent = {exists("refs/heads/main"): "abc"}
    assert committed.committed_manifest(ROOT, fake_git(absent)) is None


LAST_HELD = (
    "-c log.follow=false log -1 --format=%H --diff-filter=AM refs/heads/main -- "
    "guards/manifest.toml"
)


def test_a_manifest_the_default_branch_lost_is_read_from_the_last_commit_that_held_it() -> None:
    answers = {
        exists("refs/heads/main"): "abc",
        LAST_HELD: "def",
        "show def:guards/manifest.toml": "[[group]]",
    }
    assert committed.committed_manifest(ROOT, fake_git(answers)) == committed.Committed(
        "[[group]]", gone=True
    )
    unreadable = {exists("refs/heads/main"): "abc", LAST_HELD: "def"}
    assert committed.committed_manifest(ROOT, fake_git(unreadable)) is None


def test_run_git_answers_none_when_git_fails(tmp_path: Path) -> None:
    assert committed.run_git(tmp_path, ["rev-parse", "--verify", "--quiet", "nope"]) is None
    assert committed.run_git(tmp_path / "missing", ["status"]) is None


def test_run_git_answers_none_when_git_is_missing_or_hangs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("PATH", str(tmp_path))
    assert committed.run_git(tmp_path, ["status"]) is None
    monkeypatch.undo()

    def hang(*_args: object, **_kwargs: object) -> None:
        raise subprocess.TimeoutExpired(["git"], committed.GIT_TIMEOUT_SECONDS)

    monkeypatch.setattr(subprocess, "run", hang)
    assert committed.run_git(tmp_path, ["status"]) is None


@pytest.mark.parametrize("shadow", ["tags/main", "heads/refs/heads/main", "refs/heads/main"])
def test_a_ref_under_the_short_name_does_not_stand_in_for_the_branch(
    tmp_path: Path, shadow: str
) -> None:
    root = repository(tmp_path, {"README.md": "# A\n"})
    first = git(root, "rev-parse", "HEAD")
    write(root, "guards/manifest.toml", "[[group]]\n")
    commit(root, "chore(guards): the manifest")
    git(root, "update-ref", f"refs/{shadow}", first)
    assert committed.default_branch(root) == "refs/heads/main"
    assert committed.committed_manifest(root) == committed.Committed("[[group]]")


def test_a_manifest_renamed_away_is_not_followed_to_its_old_name(tmp_path: Path) -> None:
    root = repository(tmp_path, {"README.md": "# A\n"})
    git(root, "config", "log.follow", "true")
    write(root, "guards/old.toml", "[[group]]\n")
    commit(root, "chore(guards): an old manifest")
    git(root, "mv", "guards/old.toml", "guards/manifest.toml")
    commit(root, "chore(guards): the manifest")
    git(root, "rm", "-q", "guards/manifest.toml")
    commit(root, "chore(guards): no manifest")
    assert committed.committed_manifest(root) == committed.Committed("[[group]]", gone=True)


def test_committed_manifest_caches_present_absent_and_corrupt_entries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json  # noqa: PLC0415 # -- test-only assertion helper

    from ratchet_guards import early  # noqa: PLC0415 # -- testing cache and common-dir helpers

    root = repository(tmp_path / "present", {"guards/manifest.toml": "[[group]]\n"})
    assert committed.committed_manifest(root) == committed.Committed("[[group]]")
    cache = root / ".git" / early.MANIFEST_CACHE
    assert cache.is_file()
    oid = git(root, "rev-parse", "refs/heads/main")
    assert json.loads(cache.read_text(encoding="utf-8")) == {
        "gone": False,
        "oid": oid,
        "present": True,
        "ref": "refs/heads/main",
        "text": "[[group]]",
    }
    assert committed.committed_manifest(root) == committed.Committed("[[group]]")

    for bad in (
        "{not json",
        json.dumps({"ref": "refs/heads/main", "oid": oid, "present": "yes"}),
        json.dumps({"ref": "refs/heads/main", "oid": oid, "present": True, "text": 1, "gone": 0}),
    ):
        cache.write_text(bad, encoding="utf-8")
        assert committed.committed_manifest(root) == committed.Committed("[[group]]")

    write(root, "guards/manifest.toml", "[[group]]\nname = 'b'\n")
    commit(root, "chore: update manifest")
    assert committed.committed_manifest(root) == committed.Committed("[[group]]\nname = 'b'")

    bare = repository(tmp_path / "absent", {"README.md": "# A\n"})
    assert committed.committed_manifest(bare) is None
    assert committed.committed_manifest(bare) is None

    monkeypatch.setattr(committed, "git_common_dir", lambda _path: None)
    assert committed.committed_manifest(root) == committed.Committed("[[group]]\nname = 'b'")
    monkeypatch.undo()

    (root / ".git/packed-refs").write_text(f"{oid} refs/replace/{oid}\n", encoding="utf-8")
    assert committed.committed_manifest(root) == committed.Committed("[[group]]\nname = 'b'")


def test_git_common_dir_handles_worktrees_submodules_and_malformed_pointers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from ratchet_guards import early  # noqa: PLC0415 # -- testing pointer resolution edges

    assert early.git_common_dir(tmp_path / "missing") is None

    empty = tmp_path / "empty"
    empty.mkdir()
    (empty / ".git").write_text("", encoding="utf-8")
    assert early.git_common_dir(empty) is None

    bad_prefix = tmp_path / "bad-prefix"
    bad_prefix.mkdir()
    (bad_prefix / ".git").write_text("not-gitdir\n", encoding="utf-8")
    assert early.git_common_dir(bad_prefix) is None

    blank_target = tmp_path / "blank-target"
    blank_target.mkdir()
    (blank_target / ".git").write_text("gitdir:   \n", encoding="utf-8")
    assert early.git_common_dir(blank_target) is None

    rel_repo = tmp_path / "rel-repo"
    actual_git = tmp_path / "actual-git"
    actual_git.mkdir()
    rel_repo.mkdir()
    (rel_repo / ".git").write_text("gitdir: ../actual-git\n", encoding="utf-8")
    assert early.git_common_dir(rel_repo) == actual_git.resolve()

    common_dir = tmp_path / "common-dir"
    common_dir.mkdir()
    (actual_git / "commondir").write_text("../common-dir\n", encoding="utf-8")
    assert early.git_common_dir(rel_repo) == common_dir.resolve()

    (actual_git / "commondir").write_text("\n", encoding="utf-8")
    assert early.git_common_dir(rel_repo) == actual_git.resolve()

    real_read_text = Path.read_text

    def fail_commondir(self: Path, *args: object, **kwargs: object) -> str:
        if self.name == "commondir":
            raise OSError
        return real_read_text(self, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(Path, "read_text", fail_commondir)
    assert early.git_common_dir(rel_repo) is None
