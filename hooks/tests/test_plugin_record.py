import contextlib
import json
import os
import shlex
import shutil
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

import justfile_text
import plugin_pin
from ratchet_guards import events
from tests import repos
from tests.ratchet_shim import write_shim
from tests.support import PLUGIN_ROOT

TEMPLATE = PLUGIN_ROOT / "skills/adopt/templates/justfile"
JUSTFILE = TEMPLATE.read_text(encoding="utf-8")
NONE_FOUND = (
    "no compiled ratchet binary found: set RATCHET_BIN, install ratchet on PATH, or start an"
    " agent session here once\n"
)
USES = {"ratchet_cli", "parallel", "changed", "booted", "probed"}
HOSTILE = 'a"$(touch pwned)`touch pwned2`$HOME'


def needs_just() -> str:
    just = shutil.which("just")
    if just is None:
        pytest.skip("just is not installed")
    return just


def clean_path(root: Path, extra: str | None = None) -> str:
    just_link_dir = root.parent / ".just-bin"
    just_link_dir.mkdir(parents=True, exist_ok=True)
    link = just_link_dir / "just"
    with contextlib.suppress(FileExistsError):
        link.symlink_to(needs_just())
    base = [p for p in ("/usr/bin", "/bin") if Path(p).is_dir()]
    parts: list[str] = []
    if extra:
        parts.append(extra)
    parts.append(str(just_link_dir))
    parts.extend(base)
    return os.pathsep.join(parts)


def environment(
    root: Path,
    *,
    plugin: str | None = None,
    ratchet_bin: str | None = None,
    path: str | None = None,
) -> dict[str, str]:
    env = {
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
    env["HOME"] = str(root.parent / "empty-home")
    env["RATCHET_NO_DOWNLOAD"] = "1"
    env["PATH"] = clean_path(root, path)
    if plugin is not None:
        env["RATCHET_PLUGIN"] = plugin
    if ratchet_bin is not None:
        env["RATCHET_BIN"] = ratchet_bin
    return env


def make_plugin_with_resolver(folder: Path, target_bin: Path) -> Path:
    hook = folder / "hooks/ratchet-hook.sh"
    hook.parent.mkdir(parents=True, exist_ok=True)
    quoted = shlex.quote(str(target_bin))
    hook.write_text(
        '#!/bin/sh\nif [ "${1:-}" = "--resolve" ]; then\n'
        f"  printf '%s\\n' {quoted}\n  exit 0\nfi\n"
        f'exec {quoted} hook "$@"\n',
        encoding="utf-8",
    )
    hook.chmod(0o755)
    return folder


def make_stub_cli(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('#!/bin/sh\nprintf "ran %s\\n" "$*"\n', encoding="utf-8")
    path.chmod(0o755)
    return path


def just(
    cwd: Path,
    *args: str,
    plugin: str | None = None,
    ratchet_bin: str | None = None,
    path: str | None = None,
) -> subprocess.CompletedProcess[str]:
    env = environment(cwd, plugin=plugin, ratchet_bin=ratchet_bin, path=path)
    return subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [needs_just(), *args],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def pin_line(copy: Path | None = None) -> str:
    copy = copy or repos.installed_copy()
    version = plugin_pin.version_of(copy)
    commit = plugin_pin.commit_of(copy) or "1" * 40
    return f"- Ratchet plugin: {version} at {commit} tree {plugin_pin.copy_tree_id(copy)}\n"


def adopted(root: Path, record: str | None = None, pinned: Path | None = None) -> Path:
    repos.repository(
        root,
        {
            "justfile": JUSTFILE,
            "docs/process/binding.md": f"# B\n\n## Runner\n\n{pin_line(pinned)}",
        },
    )
    if record is not None:
        (root / ".git" / events.PLUGIN_RECORD).write_text(f"{record}\n", encoding="utf-8")
    return root


def test_an_empty_plugin_variable_is_unset_and_the_record_is_read(tmp_path: Path) -> None:
    copy = repos.installed_copy()
    shim = write_shim(tmp_path / "shim", copy)
    plugin_dir = make_plugin_with_resolver(tmp_path / "plugin", shim)
    root = adopted(tmp_path / "repo", str(plugin_dir), copy)
    for plugin in ("", None):
        done = just(root, "plugin-pin", plugin=plugin)
        assert done.returncode == 0, done.stdout + done.stderr
        assert done.stdout.splitlines()[-1] == "plugin-pin: green"


def test_a_named_plugin_wins_over_the_record(tmp_path: Path) -> None:
    copy = repos.installed_copy()
    shim = write_shim(tmp_path / "shim", copy)
    plugin_dir = make_plugin_with_resolver(tmp_path / "plugin", shim)
    root = adopted(tmp_path / "repo", str(tmp_path / "gone"), copy)
    done = just(root, "plugin-pin", plugin=str(plugin_dir))
    assert done.returncode == 0, done.stdout + done.stderr


def test_the_record_is_read_from_a_subdirectory(tmp_path: Path) -> None:
    copy = repos.installed_copy()
    shim = write_shim(tmp_path / "shim", copy)
    plugin_dir = make_plugin_with_resolver(tmp_path / "plugin", shim)
    root = adopted(tmp_path / "repo", str(plugin_dir), copy)
    below = root / "a/b"
    below.mkdir(parents=True)
    done = just(below, "plugin-pin")
    assert done.returncode == 0, done.stdout + done.stderr
    assert done.stdout.splitlines()[-1] == "plugin-pin: green"


def test_the_record_is_read_from_a_linked_work_tree(tmp_path: Path) -> None:
    copy = repos.installed_copy()
    shim = write_shim(tmp_path / "shim", copy)
    plugin_dir = make_plugin_with_resolver(tmp_path / "plugin", shim)
    root = adopted(tmp_path / "repo", str(plugin_dir), copy)
    linked = tmp_path / "linked"
    repos.git(root, "worktree", "add", "-q", str(linked), "-b", "side")
    assert not (linked / ".git").is_dir()
    done = just(linked, "plugin-pin")
    assert done.returncode == 0, done.stdout + done.stderr
    assert done.stdout.splitlines()[-1] == "plugin-pin: green"


def test_a_record_naming_a_copy_that_is_gone_fails_closed(tmp_path: Path) -> None:
    gone = tmp_path / "gone"
    root = adopted(tmp_path / "repo", str(gone))
    done = just(root, "plugin-pin")
    assert (done.returncode, done.stdout, done.stderr) == (1, NONE_FOUND, "")


def test_ratchet_bin_wins_and_runs_tier(tmp_path: Path) -> None:
    stub = make_stub_cli(tmp_path / "bin/ratchet")
    root = adopted(tmp_path / "repo", str(tmp_path / "gone"))
    done = just(root, "tier2", ratchet_bin=str(stub))
    assert done.returncode == 0, done.stdout + done.stderr
    lines = done.stdout.splitlines()
    assert lines[0] == "ran plugin-pin"
    assert lines[1].startswith("ran check --runner ")


@pytest.mark.parametrize("via", ["variable", "record", "bin"])
def test_a_folder_name_with_shell_syntax_runs_nothing(tmp_path: Path, via: str) -> None:
    folder = tmp_path / HOSTILE
    stub = make_stub_cli(folder / "ratchet")
    make_plugin_with_resolver(folder, stub)
    root = adopted(tmp_path / "repo", str(folder) if via == "record" else None)
    for recipe in (("plugin-pin",), ("commit-msg", "message"), ("settings",)):
        done = just(
            root,
            *recipe,
            plugin=str(folder) if via == "variable" else None,
            ratchet_bin=str(stub) if via == "bin" else None,
        )
        assert done.returncode == 0, done.stdout + done.stderr
        assert "ran " in done.stdout
    for where in (tmp_path, root, folder, folder.parent):
        assert not (where / "pwned").exists()
        assert not (where / "pwned2").exists()


def guarded_recipes() -> list[tuple[str, list[str]]]:
    needs_just()
    dump = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [needs_just(), "--justfile", str(TEMPLATE), "--dump", "--dump-format", "json"],
        capture_output=True,
        text=True,
        check=True,
    )
    recipes = json.loads(dump.stdout)["recipes"]
    return [
        (
            name,
            ["x"]
            * len(
                [
                    p
                    for p in recipe["parameters"]
                    if p["default"] is None and p["kind"] in {"singular", "plus"}
                ]
            ),
        )
        for name, recipe in recipes.items()
        if name != "_plugin"
        and (
            "_plugin" in [d["recipe"] for d in recipe["dependencies"]]
            or calls_guard(recipe["body"])
        )
    ]


def calls_guard(node: object) -> bool:
    if isinstance(node, list):
        return any(calls_guard(item) for item in node)
    return isinstance(node, str) and "just _plugin;" in node


def mentions(node: object) -> bool:
    if isinstance(node, list):
        if len(node) == 2 and node[0] == "variable" and node[1] in USES:
            return True
        return any(mentions(item) for item in node)
    return isinstance(node, str) and "RATCHET_BIN" in node


def test_every_recipe_that_runs_a_file_of_the_plugin_goes_through_the_guard() -> None:
    needs_just()
    dump = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [needs_just(), "--justfile", str(TEMPLATE), "--dump", "--dump-format", "json"],
        capture_output=True,
        text=True,
        check=True,
    )
    recipes = json.loads(dump.stdout)["recipes"]
    unguarded = [
        name
        for name, recipe in recipes.items()
        if name != "_plugin"
        and mentions(recipe["body"])
        and not {d["recipe"] for d in recipe["dependencies"]} & {"_plugin", "plugin-pin"}
        and not calls_guard(recipe["body"])
    ]
    assert unguarded == []
    assert justfile_text.first_dependents(JUSTFILE, "_plugin")


@pytest.mark.parametrize("plugin", [None, ""])
def test_a_recipe_that_needs_the_plugin_says_none_is_recorded_in_one_line(
    tmp_path: Path, plugin: str | None
) -> None:
    root = adopted(tmp_path / "repo")
    recipes = guarded_recipes()
    assert {"commit-msg", "settings", "conformance", "hooks-install", "plugin-pin"} <= {
        name for name, _ in recipes
    }
    with ThreadPoolExecutor(max_workers=min(8, len(recipes))) as pool:
        results = list(
            pool.map(lambda item: (item[0], just(root, item[0], *item[1], plugin=plugin)), recipes)
        )
    for name, done in results:
        assert (done.returncode, done.stdout, done.stderr) == (1, NONE_FOUND, ""), name


def test_with_no_repository_the_justfile_reads_no_file_at_the_root(tmp_path: Path) -> None:
    stubs = tmp_path / "stubs"
    log = tmp_path / "cat.log"
    repos.write(stubs, "git", "#!/bin/sh\nexit 128\n")
    repos.write(stubs, "cat", f'#!/bin/sh\necho "$@" >> "{log}"\n')
    for name in ("git", "cat"):
        (stubs / name).chmod(0o755)
    loose = tmp_path / "loose"
    loose.mkdir()
    (loose / "justfile").write_text(JUSTFILE, encoding="utf-8")
    done = just(loose, "_plugin", path=str(stubs))
    assert (done.returncode, done.stdout) == (1, NONE_FOUND)
    assert not log.exists()
