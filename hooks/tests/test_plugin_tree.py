import os
import shlex
import shutil
import stat
import subprocess
from pathlib import Path

import pytest

import plugin_pin
import release
from ratchet_guards import events
from tests import repos
from tests.ratchet_shim import write_shim

JUSTFILE = (Path(__file__).resolve().parents[2] / "skills/adopt/templates/justfile").read_text(
    encoding="utf-8"
)
HOSTILE = 'a"$(touch pwned)`touch pwned2`$HOME'
EXCLUDED_DIRS = {".git", ".in_use", "__pycache__"}
EXCLUDED_FILES = frozenset(
    {
        ".claude-plugin/commit",
        ".in_use",
        ".orphaned_at",
        "package-lock.json",
        "hooks.json",
        "plugin.json",
        "hooks/hooks.json",
        "skills/init/templates/CLAUDE.md",
    }
)
NONE_FOUND = (
    "no compiled ratchet binary found: set RATCHET_BIN, install ratchet on PATH, or start an"
    " agent session here once\n"
)


def raw_tree_id(copy: Path, scratch: Path) -> str:
    work = scratch / "oracle"
    shutil.copytree(repos.skeleton(), work / ".git", symlinks=True)
    regular: list[tuple[str, str, Path]] = []
    entries: list[str] = []
    for directory, names, files in os.walk(copy):
        linked = [name for name in names if (Path(directory) / name).is_symlink()]
        names[:] = [name for name in names if name not in EXCLUDED_DIRS]
        for name in [*files, *(name for name in linked if name in names)]:
            path = Path(directory) / name
            relative = path.relative_to(copy).as_posix()
            if relative in EXCLUDED_FILES:
                continue
            if path.is_symlink():
                sha = hash_object(work, "--stdin", feed=str(path.readlink()))
                entries.append(f"120000 {sha}\t{relative}\n")
            else:
                executable = path.stat().st_mode & stat.S_IXUSR
                mode = "100755" if executable else "100644"
                regular.append((mode, relative, path))
    if regular:
        done = subprocess.run(  # noqa: S603 # -- a fixed argv, git from PATH
            ["git", "-C", str(work), "hash-object", "-w", "--no-filters", "--stdin-paths"],  # noqa: S607
            input="\n".join(str(path) for _, _, path in regular) + "\n",
            capture_output=True,
            text=True,
            check=True,
        )
        for (mode, relative, _), sha in zip(regular, done.stdout.splitlines(), strict=True):
            entries.append(f"{mode} {sha}\t{relative}\n")
    if entries:
        subprocess.run(  # noqa: S603 # -- a fixed argv, git from PATH
            ["git", "-C", str(work), "update-index", "--index-info"],  # noqa: S607
            input="".join(entries),
            capture_output=True,
            text=True,
            check=True,
        )
    return repos.git(work, "write-tree")


def hash_object(work: Path, *args: str, feed: str | None = None) -> str:
    done = subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
        ["git", "-C", str(work), "hash-object", "-w", *args],  # noqa: S607 # -- git from PATH
        input=feed,
        capture_output=True,
        text=True,
        check=True,
    )
    return done.stdout.strip()


def release_copy(destination: Path) -> Path:
    shutil.copytree(repos.installed_copy(), destination, symlinks=True)
    return destination


def project(
    root: Path, copy: Path, tree: str, *, record: Path | None = None, extra: str = ""
) -> Path:
    version = plugin_pin.version_of(copy)
    pin = f"- Ratchet plugin: {version} at {'1' * 40} tree {tree}"
    repos.repository(
        root,
        {"justfile": JUSTFILE + extra, "docs/process/binding.md": f"# B\n\n## Runner\n\n{pin}\n"},
    )
    if record is not None:
        (root / ".git" / events.PLUGIN_RECORD).write_text(f"{record}\n", encoding="utf-8")
    return root


def clean_path(root: Path, just_binary: str) -> str:
    just_link_dir = root.parent / ".just-bin"
    just_link_dir.mkdir(parents=True, exist_ok=True)
    link = just_link_dir / "just"
    if not link.exists():
        link.symlink_to(just_binary)
    parts = [str(just_link_dir), *(p for p in ("/usr/bin", "/bin") if Path(p).is_dir())]
    return os.pathsep.join(parts)


def just(
    root: Path, *args: str, plugin: Path | None = None, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    just_binary = shutil.which("just")
    if just_binary is None:
        pytest.skip("just is not installed")
    environment = {
        name: value
        for name, value in os.environ.items()
        if name
        not in (
            "RATCHET_PLUGIN",
            "RATCHET_PLUGIN_DIR",
            "RATCHET_BIN",
            "RATCHET_VERSIONS_DIR",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
        )
        and not name.startswith("GIT_")
    }
    environment["HOME"] = str(root.parent / "empty-home")
    environment["RATCHET_NO_DOWNLOAD"] = "1"
    environment["PATH"] = clean_path(root, just_binary)
    environment.update(env or {})
    if plugin is not None:
        environment["RATCHET_PLUGIN"] = str(plugin)
    return subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just_binary, *args],
        cwd=root,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )


def with_resolver(folder: Path, binary: Path) -> Path:
    hook = folder / "hooks/ratchet-hook.sh"
    hook.parent.mkdir(parents=True, exist_ok=True)
    quoted = shlex.quote(str(binary))
    hook.write_text(
        '#!/bin/sh\nif [ "${1:-}" = "--resolve" ]; then\n'
        f"  printf '%s\\n' {quoted}\n  exit 0\nfi\n"
        f'exec {quoted} hook "$@"\n',
        encoding="utf-8",
    )
    hook.chmod(0o755)
    return folder


def test_a_matching_copy_hashes_identically_and_runs_plugin_pin(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    assert plugin_pin.copy_tree_id(copy) == pinned
    shim = write_shim(tmp_path / "shim", copy)
    done = just(
        project(tmp_path / "repo", copy, pinned),
        "plugin-pin",
        plugin=copy,
        env={"RATCHET_BIN": str(shim)},
    )
    assert done.returncode == 0, done.stdout + done.stderr
    assert done.stdout.splitlines()[-1] == "plugin-pin: green"


def test_what_a_harness_adds_to_a_copy_does_not_change_its_tree_id(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    repos.write(copy, ".in_use/4242", "1\n")
    repos.write(copy, "scripts/__pycache__/x.cpython-312.pyc", "bytes")
    repos.write(copy, ".claude-plugin/commit", f"{'1' * 40}\n")
    assert plugin_pin.copy_tree_id(copy) == pinned


def test_a_copy_with_one_byte_changed_or_extra_file_or_mode_change_changes_tree_id(
    tmp_path: Path,
) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    with (copy / "README.md").open("a", encoding="utf-8") as readme:
        readme.write("x")
    assert plugin_pin.copy_tree_id(copy) != pinned

    copy2 = release_copy(tmp_path / "copy2")
    repos.write(copy2, "scripts/extra.py", "print('extra')\n")
    assert plugin_pin.copy_tree_id(copy2) != pinned

    copy3 = release_copy(tmp_path / "copy3")
    (copy3 / "hooks/guard.py").chmod(0o644)
    assert plugin_pin.copy_tree_id(copy3) != pinned


@pytest.mark.parametrize(
    ("env_var", "rel"),
    [
        ("RATCHET_VERSIONS_DIR", ".ratchet-custom/0.15.8"),
        ("HOME", ".ratchet/versions/0.15.8"),
        ("CLAUDE_CONFIG_DIR", ".claude-custom/plugins/cache/ratchet/ratchet/0.15.8"),
        ("HOME", ".claude/plugins/cache/ratchet/ratchet/0.15.8"),
        ("CODEX_HOME", ".codex-custom/plugins/cache/ratchet/ratchet/0.15.8"),
        ("HOME", ".codex/plugins/cache/ratchet/ratchet/0.15.8"),
    ],
)
def test_a_single_folder_harness_finds_the_resolver_in_other_harness_caches(
    tmp_path: Path, env_var: str, rel: str
) -> None:
    home = tmp_path / "home"
    copy = release_copy(tmp_path / "pinned-copy")
    pinned = raw_tree_id(copy, tmp_path)
    shim = write_shim(tmp_path / "shim", copy)
    cached = with_resolver(home / rel, shim)
    assert cached.is_dir()
    root = project(tmp_path / "repo", copy, pinned, record=tmp_path / "gone")
    env = (
        {"HOME": str(home)}
        if env_var == "HOME"
        else {"HOME": str(tmp_path / "empty-home"), env_var: str(home / rel.split("/", 1)[0])}
    )
    done = just(root, "plugin-pin", env=env)
    assert done.returncode == 0, done.stdout + done.stderr
    assert done.stdout.splitlines()[-1] == "plugin-pin: green"


def test_the_id_is_the_same_under_a_hostile_global_git_configuration(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    repos.write(copy, "docs/crlf.txt", "one\r\ntwo\r\n")
    repos.write(copy, "docs/lf.txt", "one\ntwo\n")
    repos.write(copy, ".gitattributes", "* text eol=crlf filter=mangle\n")
    repos.write(copy, ".gitignore", "kept.txt\n")
    repos.write(copy, "kept.txt", "an ignored file the release holds\n")
    pinned = raw_tree_id(copy, tmp_path)
    assert plugin_pin.copy_tree_id(copy) == pinned


def test_a_folder_name_with_shell_syntax_runs_nothing(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    hostile_dir = tmp_path / HOSTILE
    shim = write_shim(hostile_dir / "bin", copy)
    with_resolver(hostile_dir, shim)
    root = project(tmp_path / "repo", copy, pinned, record=hostile_dir)
    for plugin in (None, hostile_dir):
        done = just(root, "plugin-pin", plugin=plugin)
        assert done.returncode == 0, done.stdout + done.stderr
    for where in (tmp_path, root, hostile_dir, hostile_dir.parent):
        assert not (where / "pwned").exists()
        assert not (where / "pwned2").exists()


def test_the_check_writes_nothing_into_the_projects_git_directory(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    shim = write_shim(tmp_path / "shim", copy)
    plugin_dir = with_resolver(tmp_path / "plugin", shim)
    root = project(tmp_path / "repo", copy, pinned, record=plugin_dir)

    def listing() -> list[tuple[str, int, int]]:
        found = []
        for path in sorted((root / ".git").rglob("*")):
            info = path.lstat()
            found.append((str(path.relative_to(root)), info.st_size, info.st_mtime_ns))
        return found

    before = listing()
    assert just(root, "plugin-pin").returncode == 0
    assert just(root, "plugin-pin", env={"RATCHET_BIN": str(shim)}).returncode == 0
    assert listing() == before


def test_ci_holds_the_pins_tree_id_to_the_pinned_commits(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    manifest = {".claude-plugin/plugin.json": '{"version": "1.2.3"}'}
    used = repos.repository(tmp_path / "plugin", manifest)
    commit = repos.git(used, "rev-parse", "HEAD")
    held = repos.git(used, "rev-parse", "HEAD^{tree}")
    root = tmp_path / "repo"
    for tree, expected in ((held, 0), ("f" * 40, 1)):
        repos.write(
            root,
            "docs/process/binding.md",
            f"## Runner\n\n- Ratchet plugin: 1.2.3 at {commit} tree {tree}\n",
        )
        code = plugin_pin.main(["plugin_pin.py", "--root", str(root), "--plugin", str(used)])
        out = capsys.readouterr().out
        assert code == expected, out
    assert f"commit whose tree is {held}, not the {'f' * 40} that" in out


CHILD = """
probe: _plugin
    printf '%s' "$RATCHET_BIN" > outer.txt
    printf '%s\\n' "$OTHER" > "$(git rev-parse --git-common-dir)/ratchet-plugin"
    just child

child: _plugin
    printf '%s' "$RATCHET_BIN" > inner.txt
"""


def test_a_child_just_runs_the_binary_its_parent_resolved_whatever_the_record_says_later(
    tmp_path: Path,
) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    good_bin = write_shim(tmp_path / "good-bin", copy)
    other_bin = write_shim(tmp_path / "other-bin", copy)
    good = with_resolver(tmp_path / "cache/earlier", good_bin)
    other = with_resolver(tmp_path / "elsewhere/other", other_bin)
    root = project(tmp_path / "repo", copy, pinned, record=good, extra=CHILD)
    done = just(root, "probe", env={"OTHER": str(other)})
    assert done.returncode == 0, done.stdout + done.stderr
    assert (root / "outer.txt").read_text(encoding="utf-8") == str(good_bin)
    assert (root / "inner.txt").read_text(encoding="utf-8") == str(good_bin)
    record = root / ".git" / events.PLUGIN_RECORD
    assert record.read_text(encoding="utf-8").strip() == str(other)


def release_clone(tmp_path: Path) -> tuple[Path, str, str]:
    work, merged = plugin_clone_source(tmp_path / "work")
    clone = tmp_path / "clone"
    repos.git(tmp_path, "clone", "-q", "--branch", "v1.2.3", str(work), str(clone))
    return clone, merged, repos.git(clone, "rev-parse", "HEAD")


def plugin_clone_source(work: Path) -> tuple[Path, str]:
    repos.repository(work, {".claude-plugin/plugin.json": '{"version": "1.2.3"}'})
    merged = repos.git(work, "rev-parse", "HEAD")
    repos.write(work, "CHANGELOG.md", "# Changelog\n\n## 1.2.3\n\nThe release.\n")
    repos.commit(work, "docs(core): the changelog")
    assert release.main(["release.py", "--repo", str(work)]) == 0
    return work, merged


def test_a_clone_is_the_release_only_while_it_is_the_release_commit_and_clean(
    tmp_path: Path,
) -> None:
    clone, merged, tagged = release_clone(tmp_path)
    assert plugin_pin.commit_of(clone) == merged
    repos.write(clone, ".claude-plugin/plugin.json", "dirty\n")
    assert plugin_pin.commit_of(clone) == tagged
    repos.git(clone, "checkout", "-q", "--", ".claude-plugin/plugin.json")
    assert plugin_pin.commit_of(clone) == merged
    repos.write(clone, "untracked.txt", "x\n")
    assert plugin_pin.commit_of(clone) == tagged
    (clone / "untracked.txt").unlink()
    repos.git(clone, "config", "user.email", "t@example.invalid")
    repos.git(clone, "config", "user.name", "t")
    repos.git(clone, "config", "commit.gpgsign", "false")
    repos.git(clone, "switch", "-q", "-c", "side")
    repos.write(clone, "added.txt", "x\n")
    added = repos.commit(clone, "feat(core): another file")
    assert plugin_pin.commit_of(clone) == added


def test_a_clone_that_names_a_release_but_holds_other_files_is_red(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    clone, merged, _ = release_clone(tmp_path)
    released = repos.git(clone, "rev-parse", f"{merged}^{{tree}}")
    root = tmp_path / "repo"
    repos.write(
        root,
        "docs/process/binding.md",
        f"## Runner\n\n- Ratchet plugin: 1.2.3 at {merged} tree {released}\n",
    )
    args = ["plugin_pin.py", "--root", str(root), "--plugin", str(clone)]
    assert plugin_pin.main(args) == 0
    capsys.readouterr()
    repos.write(clone, "scripts/extra.py", "print('extra')\n")
    assert plugin_pin.main(args) == 1
    assert "is 1.2.3 at" in capsys.readouterr().out


@pytest.mark.parametrize("recipe", [("conformance",), ("commit-msg", "message")])
def test_a_record_naming_a_deleted_copy_is_red_in_one_line_not_a_traceback(
    tmp_path: Path, recipe: tuple[str, ...]
) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    gone = tmp_path / "cache" / "gone"
    root = project(tmp_path / "repo", copy, pinned, record=gone)
    done = just(root, *recipe)
    assert done.returncode == 1
    assert done.stdout == NONE_FOUND
    assert "Traceback" not in done.stderr
    assert done.stderr == ""


def git_checkout_copy(destination: Path) -> tuple[Path, str]:
    checkout = release_copy(destination)
    repos.git(checkout, "init", "-q")
    repos.git(checkout, "config", "user.email", "t@example.invalid")
    repos.git(checkout, "config", "user.name", "t")
    repos.git(checkout, "config", "commit.gpgsign", "false")
    repos.git(checkout, "add", "-A", "-f")
    repos.git(checkout, "commit", "-q", "-m", "chore: snapshot plugin")
    return checkout, repos.git(checkout, "rev-parse", "HEAD")


def test_plugin_pin_passes_for_agy_codex_and_pi_layouts_and_catches_script_edits(
    tmp_path: Path,
) -> None:
    checkout, commit = git_checkout_copy(tmp_path / "checkout")
    pinned = plugin_pin.release_tree(checkout)
    assert pinned is not None
    assert pinned == plugin_pin.copy_tree_id(checkout)
    assert pinned == raw_tree_id(checkout, tmp_path / "oracle")

    version = plugin_pin.version_of(checkout)
    pin = f"- Ratchet plugin: {version} at {commit} tree {pinned}"
    root = repos.repository(
        tmp_path / "repo",
        {"justfile": JUSTFILE, "docs/process/binding.md": f"# B\n\n## Runner\n\n{pin}\n"},
    )

    agy = release_copy(tmp_path / "agy")
    (agy / "hooks/hooks.json").unlink()
    repos.write(agy, "hooks.json", '{"hooks": {}}\n')
    repos.write(agy, "plugin.json", '{"name": "ratchet"}\n')

    codex = release_copy(tmp_path / "codex")
    (codex / "skills/init/templates/CLAUDE.md").unlink()

    pi = release_copy(tmp_path / "pi")
    repos.write(pi, "package-lock.json", '{"lockfileVersion": 3}\n')

    for copy in (checkout, agy, codex, pi):
        assert plugin_pin.copy_tree_id(copy) == pinned, copy.name
        assert plugin_pin.main(["plugin_pin.py", "--root", str(root), "--plugin", str(copy)]) == 0

    repos.write(agy, "hooks/guard.py", "print('tampered')\n")
    assert plugin_pin.copy_tree_id(agy) != pinned
    assert plugin_pin.main(["plugin_pin.py", "--root", str(root), "--plugin", str(agy)]) == 1

    repos.write(pi, "scripts/plugin_pin.py", "print('tampered')\n")
    assert plugin_pin.copy_tree_id(pi) != pinned
    assert plugin_pin.main(["plugin_pin.py", "--root", str(root), "--plugin", str(pi)]) == 1


def test_hook_probe_fast_path_skips_binary_resolution(tmp_path: Path) -> None:
    copy = release_copy(tmp_path / "copy")
    pinned = raw_tree_id(copy, tmp_path)
    root = project(tmp_path / "repo", copy, pinned, record=tmp_path / "absent")
    probe_file = tmp_path / "probe.txt"
    probed = just(root, "pre-commit", env={"RATCHET_HOOK_PROBE": str(probe_file)})
    assert probed.returncode == 0, probed.stdout + probed.stderr
    assert probe_file.read_text(encoding="utf-8").strip() == "pre-commit"
