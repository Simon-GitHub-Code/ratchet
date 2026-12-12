import os
import stat
import subprocess
from pathlib import Path

import pytest

import plugin_pin
from tests import repos
from tests.ratchet_shim import write_shim
from tests.support import PLUGIN_ROOT
from tests.test_plugin_tree import (
    NONE_FOUND,
    just,
    project,
    raw_tree_id,
    release_copy,
    with_resolver,
)


def odd_tree(copy: Path) -> None:
    repos.write(copy, "tools/deep/er/file.txt", "nested\n")
    repos.write(copy, "tools/run.sh", "#!/bin/sh\n")
    (copy / "tools/run.sh").chmod(0o755)
    repos.write(copy, "a.b", "dot sorts before the slash\n")
    repos.write(copy, "a/inner.txt", "a folder named a\n")
    repos.write(copy, "café.txt", "unicode\n")
    repos.write(copy, "crlf.txt", "one\r\ntwo\r\n")
    (copy / "empty").mkdir()
    (copy / "link-to-file").symlink_to("a.b")
    (copy / "link-to-folder").symlink_to("tools")
    (copy / "dangling").symlink_to("nowhere/at/all")
    repos.write(copy, ".orphaned_at", "1763251200000\n")


def test_the_tree_id_is_git_write_trees_for_executables_links_and_nested_folders(
    tmp_path: Path,
) -> None:
    copy = release_copy(tmp_path / "copy")
    odd_tree(copy)
    pinned = raw_tree_id(copy, tmp_path)
    assert plugin_pin.copy_tree_id(copy) == pinned


def test_an_empty_folder_hashes_as_the_empty_tree(tmp_path: Path) -> None:
    (tmp_path / "nothing").mkdir()
    assert (
        plugin_pin.copy_tree_id(tmp_path / "nothing") == "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    )
    assert plugin_pin.copy_tree_id(tmp_path / "absent") is None


def test_an_unreadable_file_leaves_no_id(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    secret = copy / "secret.txt"
    secret.write_text("x\n", encoding="utf-8")
    secret.chmod(0)
    try:
        if os.access(secret, os.R_OK):
            pytest.skip("permissions are not enforced here")
        assert plugin_pin.copy_tree_id(copy) is None
    finally:
        secret.chmod(stat.S_IRUSR | stat.S_IWUSR)


def test_the_resolver_needs_no_git_when_ratchet_bin_is_set(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    log = tmp_path / "git-calls"
    fake = bin_dir / "git"
    fake.write_text(f'#!/bin/sh\necho "$@" >> {log}\nexit 1\n', encoding="utf-8")
    fake.chmod(0o755)
    stub = bin_dir / "ratchet-cli"
    stub.write_text("#!/bin/sh\necho plugin-pin: green\n", encoding="utf-8")
    stub.chmod(0o755)
    root = project(tmp_path / "repo", copy, pinned)
    path = f"{bin_dir}{os.pathsep}{os.environ['PATH']}"
    done = just(root, "plugin-pin", env={"PATH": path, "RATCHET_BIN": str(stub)})
    assert done.returncode == 0, done.stdout + done.stderr
    calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
    assert set(calls) <= {"config --get ratchet.jobs", "config --get ratchet.hook-jobs"}


def test_with_nothing_recorded_the_guard_says_so_and_not_an_unbound_variable(
    tmp_path: Path,
) -> None:
    copy = release_copy(tmp_path / "copy")
    root = project(tmp_path / "repo", copy, raw_tree_id(copy, tmp_path))
    done = just(root, "_plugin", env={"RATCHET_PLUGIN": ""})
    assert done.returncode == 1
    assert "unbound" not in done.stdout + done.stderr
    assert done.stdout == NONE_FOUND


def test_a_named_pipe_in_a_copy_is_left_out_and_never_read(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    before = plugin_pin.copy_tree_id(copy)
    os.mkfifo(copy / "pipe")
    assert plugin_pin.copy_tree_id(copy) == before


def test_a_git_directory_planted_in_a_plugin_copy_runs_no_command(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    shim = write_shim(tmp_path / "shim", copy)
    with_resolver(copy, shim)
    pinned = raw_tree_id(copy, tmp_path)
    flag = tmp_path / "ran-fsmonitor"
    repos.git(copy, "init", "-q")
    repos.git(copy, "config", "user.email", "t@example.invalid")
    repos.git(copy, "config", "user.name", "t")
    repos.git(copy, "config", "commit.gpgsign", "false")
    repos.git(copy, "add", "-A", "-f")
    repos.git(copy, "commit", "-q", "-m", "planted")
    repos.git(copy, "config", "core.fsmonitor", f"touch {flag}; true")
    root = project(tmp_path / "repo", copy, pinned)
    done = just(root, "_plugin", plugin=copy)
    assert done.returncode == 0, done.stdout + done.stderr
    assert not flag.exists()


def test_a_folder_a_tier_hashed_is_read_without_git(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    copy = release_copy(tmp_path / "copy")
    (copy / ".git").mkdir()
    repos.write(copy, ".claude-plugin/commit", f"{'2' * 40}\n")
    monkeypatch.delenv("RATCHET_PLUGIN_CHECKED", raising=False)
    assert not plugin_pin.checked_folder(copy)
    assert plugin_pin.commit_of(copy) == plugin_pin.UNREADABLE
    monkeypatch.setenv("RATCHET_PLUGIN_CHECKED", f"D{'3' * 40} {copy}")
    assert plugin_pin.checked_folder(copy)
    assert plugin_pin.commit_of(copy) == "2" * 40
    assert plugin_pin.release_tree(copy) == plugin_pin.copy_tree_id(copy)


def test_pure_cli_template_never_invokes_python_so_python_env_cannot_hijack_it(
    tmp_path: Path,
) -> None:
    template = (PLUGIN_ROOT / "skills/adopt/templates/justfile").read_text(encoding="utf-8")
    assert "python3" not in template
    flag = tmp_path / "ran-evil"
    hijack = tmp_path / "hijack"
    hijack.mkdir()
    (hijack / "json.py").write_text(f"open({str(flag)!r}, 'w').close()\n", encoding="utf-8")
    startup = tmp_path / "startup.py"
    startup.write_text(f"open({str(flag)!r}, 'w').close()\n", encoding="utf-8")
    stub = tmp_path / "ratchet-cli"
    stub.write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
    stub.chmod(0o755)
    copy = release_copy(tmp_path / "copy")
    root = project(tmp_path / "repo", copy, raw_tree_id(copy, tmp_path))
    done = just(
        root,
        "plugin-pin",
        env={
            "RATCHET_BIN": str(stub),
            "PYTHONPATH": str(hijack),
            "PYTHONSTARTUP": str(startup),
            "PYTHONINSPECT": "1",
            "PYTHONHOME": "/nonexistent/ratchet-home",
        },
    )
    assert done.returncode == 0, done.stdout + done.stderr
    assert not flag.exists()


def test_non_executable_or_directory_ratchet_bin_is_refused(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    root = project(tmp_path / "repo", copy, raw_tree_id(copy, tmp_path))
    plain = tmp_path / "not-exec"
    plain.write_text("#!/bin/sh\necho nope\n", encoding="utf-8")
    plain.chmod(0o644)
    folder = tmp_path / "a-dir"
    folder.mkdir()
    for bad in (plain, folder):
        done = just(root, "_plugin", env={"RATCHET_BIN": str(bad)})
        assert (done.returncode, done.stdout) == (1, NONE_FOUND)


def test_ratchet_hook_sh_resolve_fails_closed_without_binary(tmp_path: Path) -> None:
    hook = PLUGIN_ROOT / "hooks/ratchet-hook.sh"
    done = subprocess.run(  # noqa: S603 # -- fixed argv; hook script under test
        ["/bin/sh", str(hook), "--resolve"],
        env={
            "PATH": "/usr/bin:/bin",
            "HOME": str(tmp_path / "empty-home"),
            "RATCHET_NO_DOWNLOAD": "1",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 2
    assert done.stdout == ""
    assert "ratchet-hook:" in done.stderr
