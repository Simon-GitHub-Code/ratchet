import functools
import io
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import AbstractContextManager, contextmanager
from dataclasses import replace
from pathlib import Path

import pytest

import conformance
import gatelib
import owed
import parallel
import project_bite
import runrecord
import schedule
from tests import repos
from tests.repos import branch, commit, git, repository, write
from tests.servers import gone

TABLE = "| Question | Tool | Tier | Threshold source | Entry point |\n|---|---|---|---|---|\n"
LINT = 'if grep -rl planted src; then echo "L001 a planted fault"; exit 1; fi'
TESTS = 'ls tests/*.t >/dev/null 2>&1 || { echo "no test to run"; exit 1; }'
PLANT = 'write = { path = "src/_bite.txt", content = "planted\\n" }'
STOPS_WITHIN = 3
MANIFEST = (
    '[[group]]\nname = "tool-config"\nreason = "The rules of a gate."\npaths = ["lint.cfg"]\n'
)


def bite(gate: str, name: str, fault: str = PLANT, *, expect: str = "L001") -> str:
    return f'[[bite]]\ngate = "{gate}"\nname = "{name}"\n{fault}\nexpect = "{expect}"\n'


def row(name: str, tier: str = "0", tool: str = "a tool") -> str:
    return f"| {name} | {tool} | {tier} | | `sh gate {name}` |\n"


def project(
    root: Path,
    gates: dict[str, str],
    registry: str | None,
    *,
    rows: str | None = None,
    speed: str = "",
) -> Path:
    cases = "".join(f"{name})\n{body}\n;;\n" for name, body in gates.items())
    table = TABLE + (rows if rows is not None else "".join(row(name) for name in gates))
    files = {
        "docs/process/binding.md": (
            f"# Binding\n\n## Gates\n\n{table}\n## Speed\n\n| a | b |\n{speed}"
        ),
        "gate": f'#!/bin/sh\ncase "$1" in\n{cases}esac\n',
        "src/code.txt": "clean\n",
        "tests/one.t": "a test\n",
        ".gitignore": "ignored/\n*.secret\n",
    }
    if registry is not None:
        files["quality/bites.toml"] = registry
    root.mkdir(exist_ok=True)
    return repository(root, files)


TIMING = re.compile(r" \(\d+\.\ds, lane \d+(; [^)]*)?\)")
AID = re.compile(r"^bite: (limit|load|slowest): .*\n", re.MULTILINE)


def shown(capsys: pytest.CaptureFixture[str]) -> str:
    return AID.sub("", TIMING.sub("", capsys.readouterr().out))


def prove(root: Path, *flags: str) -> int:
    return project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "1", *flags])


def the_record(root: Path, path: Path) -> bool:
    return path in {root / gatelib.STATE, root / runrecord.TIMING}


def state(root: Path) -> tuple[list[str], str, list[str]]:
    paths = sorted(
        str(path)
        for path in root.rglob("*")
        if ".git" not in path.parts and not the_record(root, path)
    )
    status = git(root, "status", "--porcelain", "--untracked-files=all").splitlines()
    tree = [line for line in status if line != f"?? {runrecord.TIMING}"]
    return tree, git(root, "rev-parse", "HEAD"), paths


@pytest.fixture(autouse=True)
def scratch(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    directory = tmp_path / "scratch"
    directory.mkdir()
    repos.skeleton()
    monkeypatch.setattr(tempfile, "tempdir", str(directory))
    monkeypatch.delenv(project_bite.BITING, raising=False)
    return directory


def test_a_gate_that_goes_red_on_its_fault_bites_and_the_real_tree_is_untouched(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    write(root, "untracked.txt", "seen by git\n")
    before = state(root)
    assert prove(root) == 0
    out = shown(capsys).splitlines()
    assert out[0] == "bite: lint: a planted word: bites"
    assert out[1].startswith("bite: green: 1 of 1 faults bit, over 1 gates in ")
    assert state(root) == before
    assert list(scratch.iterdir()) == []


def test_each_way_a_gate_fails_to_bite_is_named_and_red(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "asleep": "echo fine",
        "broken": "echo broken from the start; exit 1",
        "vague": "if grep -rl planted src; then echo something else; exit 1; fi",
        "echoing": f"echo L001 is what I look for\n{LINT.replace('L001 ', '')}",
        "absent": "exit 0",
    }
    rows = "".join(row(name) for name in gates).replace("`sh gate absent`", "`no-such-program x`")
    registry = "".join(bite(name, "a planted word") for name in gates).replace('"absent"', '"x"')
    root = project(tmp_path / "repo", gates, registry, rows=rows)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: asleep: a planted word: DOES NOT BITE\n  the gate is green with the fault" in out
    assert "bite: broken: a planted word: RED BEFORE THE FAULT\n  broken from the start" in out
    assert "bite: vague: a planted word: RED FOR ANOTHER REASON\n" in out
    assert (
        "  the gate is red, and its output lacks 'L001'\n  src/_bite.txt\n  something else" in out
    )
    assert "  the gate is red, and 'L001' is in its output as often as when it is green" in out
    assert "bite: x: a planted word: RED BEFORE THE FAULT\n  cannot run no-such-program" in out
    assert "bite: red: 0 of 5 faults bit, over 5 gates in " in out


def test_words_a_recipe_echoes_on_every_run_count_only_when_the_fault_adds_to_them(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"lint": f"echo the recipe says L001\n{LINT}"}
    root = project(tmp_path / "repo", gates, bite("lint", "a planted word"))
    assert prove(root) == 0
    assert "bite: lint: a planted word: bites" in shown(capsys)


def test_an_emptied_collection_is_a_fault_and_comes_back_for_the_next_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"tests": TESTS, "after": "test -f tests/one.t && test -f top.t && test -d deep/er"}
    registry = (
        bite("tests", "no test", 'remove = ["tests/**"]', expect="no test to run")
        + bite(
            "tests", "no directory", 'remove = ["tests/**", "top.t", "deep/**"]', expect="no test"
        )
        + bite("after", "no file at the top", 'remove = ["top.t"]', expect="x")
        + bite("after", "a directory that keeps one", 'remove = ["deep/keep.txt"]', expect="x")
    )
    root = project(tmp_path / "repo", gates, registry)
    write(root, "top.t", "at the top\n")
    write(root, "deep/er/two.t", "nested\n")
    write(root, "deep/keep.txt", "stays\n")
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: tests: no test: bites" in out
    assert "bite: tests: no directory: bites" in out
    assert "bite: after: no file at the top: RED FOR ANOTHER REASON" in out
    assert "bite: after: a directory that keeps one: DOES NOT BITE" in out


def test_a_fault_that_cannot_be_planted_is_red_and_says_why(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    write(tmp_path / "repo", "quality/bites/bad.patch", "not a diff\n")
    registry = (
        bite("lint", "no such file", 'remove = ["benchmarks/**"]')
        + bite("lint", "a broken patch", 'patch = "quality/bites/bad.patch"')
        + bite("lint", "an ignored file", 'write = { path = "ignored/x.txt", content = "planted" }')
        + bite("lint", "a planted word")
    )
    root = project(tmp_path / "repo", {"lint": LINT}, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: no such file: THE FAULT WAS NOT PLANTED\n" in out
    assert (
        "  no file matches benchmarks/**: the collection is empty already, and the gate was" in out
    )
    assert "bite: lint: a broken patch: THE FAULT WAS NOT PLANTED\n  git apply" in out
    assert (
        "bite: lint: an ignored file: THE FAULT WAS NOT PLANTED\n  ignored/x.txt is ignored" in out
    )
    assert "bite: lint: a planted word: bites" in out


def test_a_patch_and_a_new_file_are_changes_git_sees(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    patch = (
        "--- a/src/code.txt\n+++ b/src/code.txt\n@@ -1 +1 @@\n-clean\n+changed\n"
        "--- /dev/null\n+++ b/src/new.txt\n@@ -0,0 +1 @@\n+new\n"
    )
    gates = {"diff": "git diff --name-only | grep src/ && exit 1; exit 0"}
    registry = bite(
        "diff", "two files", 'patch = "quality/bites/two.patch"', expect="src/new.txt"
    ) + bite(
        "diff",
        "one new file",
        'write = { path = "src/more.txt", content = ["a", "b\\n"] }',
        expect="more",
    )
    write(tmp_path / "repo", "quality/bites/two.patch", patch)
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_a_replace_keeps_biting_after_an_unrelated_edit_breaks_the_same_patch(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    lines = "".join(f"line {n}\n" for n in range(8))
    patch = "--- a/src/code.txt\n+++ b/src/code.txt\n@@ -1,4 +1,4 @@\n line 0\n-line 1\n+planted\n"
    patch += " line 2\n line 3\n"
    registry = bite(
        "lint",
        "by replace",
        'replace = { path = "src/code.txt", old = "line 1\\n", new = "planted\\n" }',
    ) + bite("lint", "by patch", 'patch = "quality/bites/p.patch"')
    write(tmp_path / "repo", "quality/bites/p.patch", patch)
    root = project(tmp_path / "repo", {"lint": LINT}, registry)
    write(root, "src/code.txt", lines)
    commit(root, "feat(core): eight lines")
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2
    write(root, "src/code.txt", lines.replace("line 2\n", "line 2\nan unrelated line\n"))
    commit(root, "feat(core): an unrelated line")
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: by replace: bites\n" in out
    assert "bite: lint: by patch: THE FAULT WAS NOT PLANTED\n  git apply" in out


def test_a_replace_may_change_several_places_and_leaves_the_tree_as_it_was(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    fault = (
        'replace = [{ path = "src/code.txt", old = "clean", new = "plan" },'
        ' { path = "src/code.txt", old = "plan\\n", new = "planted\\n" }]'
    )
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "two steps", fault))
    before = state(root)
    assert prove(root) == 0
    assert "bite: lint: two steps: bites" in shown(capsys)
    assert state(root) == before


@pytest.mark.parametrize(
    "case",
    [
        ('path = "src/code.txt", old = "absent", new = "x"', "src/code.txt no longer holds"),
        ('path = "gate", old = "planted", new = "x"', "in more than one place; lengthen"),
        ('path = "src", old = "clean", new = "x"', "src is not a file in the copy"),
        ('path = "nowhere.txt", old = "clean", new = "x"', "nowhere.txt is not a file in the copy"),
        ('path = "ignored/x.txt", old = "clean", new = "x"', "ignored/x.txt is ignored by git"),
        ('path = "dir-link/x.txt", old = "clean", new = "x"', "dir-link/x.txt is reached through"),
        ('path = ".git/config", old = "bare", new = "x"', ".git/config is not a path in the work"),
        ('path = "file-link", old = "clean", new = "x"', "file-link is reached through a symbolic"),
    ],
)
def test_a_replace_that_no_longer_applies_is_red_and_says_why(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], case: tuple[str, str]
) -> None:
    swap, says = case
    outside = tmp_path / "outside.txt"
    outside.write_text("clean\n", encoding="utf-8")
    root = project(
        tmp_path / "repo", {"lint": LINT}, bite("lint", "gone", f"replace = {{ {swap} }}")
    )
    (root / "file-link").symlink_to(outside)
    (root / "dir-link").symlink_to("ignored", target_is_directory=True)
    commit(root, "feat(core): a link out of the repository and one to what git ignores")
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: gone: THE FAULT WAS NOT PLANTED\n" in out
    assert says in out
    assert outside.read_text(encoding="utf-8") == "clean\n"


def test_a_committed_fault_is_in_history_for_one_run_only(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "history": 'git log -1 --format=%s | grep "test(bite)" && exit 1\n'
        "git diff --cached --quiet",
        "later": f'test "$(git rev-list --count HEAD)" = 1 && test -z "$(git status --porcelain)"\n'
        f"{LINT}",
    }
    registry = bite("history", "a commit", f"{PLANT}\ncommit = true", expect="test(bite): a commit")
    root = project(tmp_path / "repo", gates, registry + bite("later", "a planted word"))
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_what_a_gate_leaves_in_the_copy_is_gone_before_the_next_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "messy": f"echo residue > left.txt; echo more >> src/code.txt; mkdir -p ignored\n"
        f"echo kept > ignored/cache\n{LINT}",
        "tidy": f'test ! -e left.txt && test "$(cat src/code.txt)" = clean && test -f ignored/cache'
        f"\n{LINT}",
    }
    registry = bite("messy", "a planted word") + bite("tidy", "a planted word")
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_args_are_appended_and_each_set_of_args_has_its_own_green_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"fuzz": f'test "$2" = red && {{ echo "refused $2"; exit 1; }}\n{LINT}'}
    registry = (
        bite("fuzz", "a planted word")
        + bite("fuzz", "with seconds", f'{PLANT}\nargs = ["5"]')
        + bite("fuzz", "red from the start", f'{PLANT}\nargs = ["red"]')
    )
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert out.count(": bites\n") == 2
    assert "bite: fuzz: red from the start: RED BEFORE THE FAULT\n  refused red" in out


def test_a_copy_holds_what_git_sees_and_setup_and_include_supply_the_rest(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    needs = "test -f built.secret && test -f ignored/data/a.txt && test -f env.secret"
    gates = {
        "lint": f"{needs} && test ! -e other.secret && test -L link && test ! -e gone.txt\n{LINT}"
    }
    registry = (
        'setup = ["touch built.secret"]\n'
        'include = ["ignored/data", "env.secret", "missing.secret"]\n'
    )
    root = project(tmp_path / "repo", gates, registry + bite("lint", "a planted word"))
    write(root, "ignored/data/a.txt", "a\n")
    write(root, "env.secret", "KEY=1\n")
    write(root, "other.secret", "not for the copy\n")
    write(root, "gone.txt", "tracked, then deleted\n")
    (root / "link").symlink_to("src/code.txt")
    commit(root, "feat(core): a link and a file")
    (root / "gone.txt").unlink()
    assert prove(root) == 0
    assert "bite: lint: a planted word: bites" in shown(capsys)


def test_a_setup_that_fails_is_red_and_plants_nothing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    registry = "setup = [\"sh -c 'echo no lockfile; exit 3'\"]\n" + bite("lint", "a planted word")
    root = project(tmp_path / "repo", {"lint": LINT}, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert "setup `sh -c 'echo no lockfile; exit 3'` exited 3 in the scratch copy" in out
    assert out.endswith("no lockfile\nbite: red\n")


def test_a_detached_head_a_remote_head_and_a_linked_worktree_are_copied(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"refs": f"git rev-parse -q --verify origin/HEAD >/dev/null || exit 1\n{LINT}"}
    root = project(tmp_path / "repo", gates, bite("refs", "a planted word"))
    git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
    git(root, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")
    linked = tmp_path / "linked"
    git(root, "worktree", "add", "-q", "--detach", str(linked))
    assert prove(linked) == 0
    assert "bite: refs: a planted word: bites" in shown(capsys)


def test_lanes_run_at_once_each_in_a_copy_of_its_own(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = dict.fromkeys(
        ("one", "two", "three"),
        f"test -e src/_bite.txt || {{ touch started; sleep 0.2; test -e started; }}\n{LINT}",
    )
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root, "--jobs", "2") == 0
    out = shown(capsys)
    assert out.count(": bites\n") == 3
    assert prove(root, "--jobs", "0") == 0


def test_ratchet_jobs_caps_the_lanes_as_it_caps_the_gates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    gates = dict.fromkeys(("one", "two", "three"), LINT)
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    seen: list[int] = []

    def record(
        _root: Path, _registry: object, _tasks: object, *, lanes: int, limit: float | None
    ) -> int:
        assert limit is None
        seen.append(lanes)
        return 0

    monkeypatch.setattr(project_bite, "proof", record)
    for value in ("1", "2", "64"):
        monkeypatch.setenv("RATCHET_JOBS", value)
        assert project_bite.main(["project_bite.py", "--root", str(root)]) == 0
    assert seen == [1, 2, min(project_bite.MAX_LANES, len(gates))]


def test_one_gate_is_proven_alone_before_the_registry_is_whole(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"lint": LINT, "unproven": "exit 0"}
    root = project(tmp_path / "repo", gates, bite("lint", "a planted word"))
    assert prove(root) == 1
    assert "gate 'unproven' (unproven) is bound to a tool and no [[bite]]" in shown(capsys)
    assert prove(root, "--gate", "lint") == 0
    assert "bite: green: 1 of 1 faults bit, over 1 gates" in shown(capsys)
    assert prove(root, "--gate", "unproven") == 1
    assert shown(capsys) == ("no bite to run: a gate with nothing to run is red\nbite: red\n")

    two = project(
        tmp_path / "two",
        {"lint": LINT, "fmt": LINT},
        bite("lint", "a planted word") + "\n" + bite("fmt", "a planted word"),
    )
    assert prove(two, "--gate", "lint", "fmt") == 0
    assert "bite: green: 2 of 2 faults bit, over 2 gates" in shown(capsys)


def changed(root: Path) -> Path:
    write(root, "guards/manifest.toml", MANIFEST)
    write(root, "lint.cfg", "rules = all\n")
    commit(root, "feat(core): a manifest")
    branch(root)
    return root


def test_a_pull_request_that_touches_no_gate_proves_nothing(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = changed(project(tmp_path / "repo", {"broken": "exit 1"}, bite("broken", "a word")))
    write(root, "src/more.txt", "product code\n")
    write(root, "quality/thresholds.toml", "[coverage]\nlines = 90\n")
    commit(root, "feat(core): more")
    assert prove(root, "--changed") == 0
    assert shown(capsys) == (
        "bite: green: the change touches no path that defines a gate; nothing to prove\n"
    )
    assert list(scratch.iterdir()) == []


GATES = {"lint": LINT, "tests": LINT, "slow": "exit 1"}
GATE_ROWS = row("lint") + row("tests", "1") + row("slow", "2")
WORD = "a planted word"
BINDING = "docs/process/binding.md"
REGISTRY = "quality/bites.toml"
PATCH_FILE = "--- a/src/code.txt\n+++ b/src/code.txt\n@@ -1 +1 @@\n-clean\n+planted\n"
COMMANDS_MANIFEST = MANIFEST + (
    '[[group]]\nname = "gate-commands"\nreason = "What a gate runs."\n'
    'paths = ["justfile", "scripts/check.sh", "sub/justfile", "scripts/lint.sh"]\n'
)
JUSTFILE = (
    "lint:\n    sh gate lint\n"
    "tests: prepare\n    sh gate tests\n    just finish\n"
    "slow:\n    sh gate slow\n"
    "prepare:\n    echo prepare\n"
    "finish:\n    echo finish\n"
)
JUST_ROWS = GATE_ROWS.replace("`sh gate ", "`just ")
PIN = "- Ratchet plugin: 0.1.0 at " + "0" * 40
NOTHING = "bite: green: the change affects no gate of tiers 0 and 1; nothing to prove\n"


def every(why: str) -> str:
    return f"bite: fallback: {why}; proving every gate"


def deferred_msg(why: str) -> str:
    return f"bite: deferred: {why}; leaving the whole proof to bite-all"


def registry_of(*extra: str) -> str:
    return "".join(bite(name, WORD) for name in GATES) + "".join(extra)


def targeted(
    tmp_path: Path,
    *,
    rows: str = GATE_ROWS,
    registry: str | None = None,
    files: dict[str, str] | None = None,
    inserts: str = "",
) -> Path:
    root = project(tmp_path / "repo", GATES, registry or registry_of(), rows=rows)
    if inserts:
        replaced(root, BINDING, "## Speed", f"{inserts}\n## Speed")
    write(root, "guards/manifest.toml", COMMANDS_MANIFEST)
    for path, text in {"lint.cfg": "x\n", "scripts/check.sh": "x\n", **(files or {})}.items():
        write(root, path, text)
    commit(root, "feat(core): a manifest")
    branch(root)
    return root


def with_reads(bullets: str) -> str:
    return f"## What each gate reads\n\n{bullets}"


def replaced(root: Path, path: str, *edit: str) -> None:
    old, new = edit
    text = (root / path).read_text(encoding="utf-8")
    assert old in text
    write(root, path, text.replace(old, new, 1))


def proved(out: list[str]) -> list[str]:
    return [line.split(":")[1].strip() for line in out if line.endswith(": bites")]


def test_a_bite_added_or_changed_proves_its_gate_and_says_why(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    replaced(root, REGISTRY, 'expect = "L001"', 'expect = "L001 a planted"')
    write(root, REGISTRY, (root / REGISTRY).read_text() + bite("tests", "another"))
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[0] == f"bite: a gate may have changed ({REGISTRY})"
    assert out[1:3] == [f"bite: lint: bite `{WORD}` changed", "bite: tests: bite `another` added"]
    assert proved(out) == ["lint", "tests", "tests"]


def test_a_bite_that_moves_to_another_gate_counts_under_both(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, registry=registry_of(bite("tests", "second")))
    replaced(root, REGISTRY, 'gate = "tests"\nname = "second"', 'gate = "lint"\nname = "second"')
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1:3] == ["bite: lint: bite `second` added", "bite: tests: bite `second` removed"]
    assert proved(out) == ["lint", "lint", "tests"]


def test_a_removed_bite_names_its_gate(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    root = targeted(tmp_path, registry=registry_of(bite("tests", "second")))
    write(root, REGISTRY, registry_of())
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == "bite: tests: bite `second` removed"
    assert proved(out) == ["tests"]


def test_a_change_to_setup_is_deferred_and_proves_nothing(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    write(root, REGISTRY, 'setup = ["true"]\n\n' + (root / REGISTRY).read_text())
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    why = f"{REGISTRY} changed `setup` or `include`, which every copy holds"
    assert out[1] == deferred_msg(why)
    assert proved(out) == []
    assert list(scratch.iterdir()) == []


def patched(tmp_path: Path) -> Path:
    named = bite("tests", "by patch", 'patch = "quality/bites/p.patch"')
    registry = bite("lint", WORD) + named + bite("slow", WORD)
    return targeted(tmp_path, registry=registry, files={"quality/bites/p.patch": PATCH_FILE})


def test_a_patch_a_bite_names_proves_that_bites_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = patched(tmp_path)
    write(root, "quality/bites/p.patch", PATCH_FILE.replace("+planted", "+planted again"))
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[0] == "bite: a gate may have changed (quality/bites/p.patch)"
    assert out[1] == "bite: tests: patch quality/bites/p.patch is named by bite `by patch`"
    assert proved(out) == ["tests"]


def test_a_file_under_the_bites_directory_no_bite_names_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = patched(tmp_path)
    write(root, "quality/bites/helper.sh", "echo setup helper\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    why = "quality/bites/helper.sh is under quality/bites/ and no bite names it as its patch, so"
    assert out[1] == deferred_msg(f"{why} setup may run it")
    assert proved(out) == []


def test_a_binding_row_that_changed_proves_its_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    replaced(root, BINDING, "| tests | a tool | 1 |", "| tests | a tool | 0 |")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == "bite: tests: the binding's row `tests` changed"
    assert proved(out) == ["tests"]


SUITES = (
    "## Tests\n\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n"
    "| unit | `sh gate tests` | `tests/**` | `just test-files` |\n"
    "| slow | `sh gate slow` | `slow/**` | `none: it boots the whole service` |\n"
)


def suited(tmp_path: Path) -> Path:
    gates = {**GATES, "tests-changed": LINT}
    rows = GATE_ROWS + row("tests-changed", "1")
    registry = registry_of(bite("tests-changed", WORD))
    root = project(tmp_path / "repo", gates, registry, rows=rows)
    replaced(root, BINDING, "## Speed", f"{SUITES}\n## Speed")
    write(root, "guards/manifest.toml", COMMANDS_MANIFEST)
    write(root, "lint.cfg", "x\n")
    commit(root, "feat(core): a manifest")
    branch(root)
    return root


def test_a_changed_suites_row_proves_tests_changed_and_no_other_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = suited(tmp_path)
    replaced(
        root,
        BINDING,
        "| unit | `sh gate tests` | `tests/**` |",
        "| unit | `sh gate tests` | `t/**` |",
    )
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == "bite: tests-changed: the binding's suites row `unit` changed"
    assert proved(out) == ["tests-changed"]


def test_an_added_or_removed_suites_row_names_the_gate_once_for_each_row(
    tmp_path: Path,
) -> None:
    root = suited(tmp_path)
    replaced(
        root,
        BINDING,
        "| slow | `sh gate slow` | `slow/**` | `none: it boots the whole service` |\n",
        "",
    )
    replaced(
        root, BINDING, "\n## Speed", "| big | `sh gate slow` | `big/**` | `just big` |\n\n## Speed"
    )
    base = gatelib.base_commit(root)
    assert project_bite.binding_causes(root, base) == [
        project_bite.Cause("tests-changed", "the binding's suites row `big` changed"),
        project_bite.Cause("tests-changed", "the binding's suites row `slow` changed"),
    ]


def test_a_padded_suites_table_changes_no_row(tmp_path: Path) -> None:
    root = suited(tmp_path)
    replaced(root, BINDING, "| --- | --- | --- | --- |", "| ----- | ----- | ----- | ----- |")
    replaced(root, BINDING, "| unit |", "| unit    |")
    assert project_bite.binding_causes(root, gatelib.base_commit(root)) == []


def test_a_binding_change_beside_the_suites_table_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = suited(tmp_path)
    replaced(root, BINDING, "## Tests\n", "## Tests\n\nA word more.\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg(f"{BINDING} changed outside its gate rows, which a gate may read")
    assert proved(out) == []


def test_a_binding_without_a_suites_table_has_no_suites_cause(tmp_path: Path) -> None:
    root = targeted(tmp_path)
    replaced(root, BINDING, "| tests | a tool | 1 |", "| tests | a tool | 0 |")
    causes = project_bite.binding_causes(root, gatelib.base_commit(root))
    assert {c.gate for c in causes} == {"tests"}


def test_a_binding_change_outside_the_rows_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    replaced(root, BINDING, "| a | b |", "| a | c |")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg(f"{BINDING} changed outside its gate rows, which a gate may read")
    assert proved(out) == []


TREE = " tree " + "1" * 40


@pytest.mark.parametrize(
    ("old", "new"),
    [
        (PIN, PIN.replace("0.1.0", "0.2.0")),
        (PIN + TREE, PIN.replace("0.1.0", "0.2.0") + TREE),
        (PIN, PIN + TREE),
        (PIN + TREE, PIN + TREE.replace("1", "2")),
        (PIN + TREE, ""),
    ],
    ids=["version", "tree form, version", "tree added", "tree changed", "line removed"],
)
def test_a_change_to_the_plugin_pin_line_alone_proves_every_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], *, old: str, new: str
) -> None:
    root = targeted(tmp_path, inserts=f"{old}\n")
    replaced(root, BINDING, old, new)
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == every("the plugin pin changed, and the plugin supplies gates")
    assert proved(out) == ["lint", "tests"]


@pytest.mark.parametrize(
    "path", ["scripts/check.sh", "lint.cfg"], ids=["gate-commands", "tool-config"]
)
def test_a_path_that_names_no_gate_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], path: str
) -> None:
    verb = "runs" if path.startswith("scripts") else "reads"
    why = f"{path} changed, and no record says which gate {verb} it"
    root = targeted(tmp_path)
    write(root, path, "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg(why)
    assert proved(out) == []


def test_a_path_in_tool_config_and_fitness_is_deferred_whatever_the_bullets_say(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    fitness = '[[group]]\nname = "fitness"\nreason = "A fitness test."\npaths = ["lint.cfg"]\n'
    files = {"guards/manifest.toml": COMMANDS_MANIFEST + fitness}
    root = targeted(
        tmp_path, inserts=with_reads("- lint: lint.cfg\n- tests: src/**\n"), files=files
    )
    write(root, "lint.cfg", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert proved(out) == []
    assert out[1].startswith("bite: deferred: lint.cfg")
    assert out[1].endswith("leaving the whole proof to bite-all")


def test_a_path_no_row_names_proves_the_gates_whose_bullet_reads_it_and_those_with_none(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, inserts=with_reads("- lint: lint.cfg\n"))
    write(root, "lint.cfg", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1:3] == [
        "bite: lint: lint.cfg changed, and `lint` reads it",
        "bite: tests: lint.cfg changed, and `tests` has no bullet under ## What each gate reads",
    ]
    assert proved(out) == ["lint", "tests"]


def test_a_gate_whose_bullet_names_none_of_the_changed_paths_is_left_out(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    reads = "- lint: lint.cfg\n- tests: src/**, docs\n"
    root = targeted(tmp_path, inserts=with_reads(reads))
    write(root, "lint.cfg", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == "bite: lint: lint.cfg changed, and `lint` reads it"
    assert proved(out) == ["lint"]
    assert not any(line.startswith("bite: fallback") for line in out)


def test_a_path_that_is_not_tool_config_ignores_the_bullets_and_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, inserts=with_reads("- lint: scripts/lint.sh\n- tests: src/**\n"))
    write(root, "scripts/check.sh", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    why = "scripts/check.sh changed, and no record says which gate runs it"
    assert out[1] == deferred_msg(why)
    assert proved(out) == []


def test_a_question_in_two_rows_defers_a_binding_change(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    twin = row("lint", "1", tool="none").replace("`sh gate lint`", "`sh gate other`")
    root = targeted(tmp_path, rows=GATE_ROWS + twin)
    replaced(root, BINDING, "| tests | a tool | 1 |", "| tests | a tool | 0 |")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    why = f"{BINDING} has two gate rows for one question, so one could hide behind the other"
    assert out[1] == deferred_msg(why)
    assert proved(out) == []


def test_a_changed_row_that_names_no_gate_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, rows=GATE_ROWS + row("extra", tool="none"))
    replaced(root, BINDING, "`sh gate extra`", "")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg("the binding's row `extra` changed and names no gate")
    assert proved(out) == []


def test_a_change_that_affects_only_a_tier_2_gate_says_so_and_proves_nothing(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    replaced(root, BINDING, "| slow | a tool | 2 |", "| slow | a tool | 3 |")
    assert prove(root, "--changed") == 0
    out = shown(capsys)
    assert out.endswith(NOTHING)
    assert "touches no path" not in out
    assert list(scratch.iterdir()) == []


LINES = "first\nsecond\nthird\nfourth\nfifth\nsixth\n"
SECOND = (
    "--- a/src/code.txt\n+++ b/src/code.txt\n@@ -1,3 +1,3 @@\n first\n-second\n+planted\n third\n"
)
BROKEN = (
    "bite 'deep fault' of gate 'slow' cannot be planted: quality/bites/p.patch no longer applies:"
    " error: patch failed: src/code.txt:1; error: src/code.txt: patch does not apply; make the"
    " patch again against the file as it is now"
)


def deep(tmp_path: Path, fault: str, *, setup: str = "") -> Path:
    registry = setup + bite("lint", WORD) + bite("tests", WORD) + bite("slow", "deep fault", fault)
    files = {"quality/bites/p.patch": SECOND, "src/code.txt": LINES, "bench/one.b": "a\n"}
    return targeted(tmp_path, registry=registry, files=files)


@pytest.mark.parametrize(
    "case",
    [
        ('patch = "quality/bites/p.patch"', ("first\n", "renamed\n"), BROKEN),
        (
            'replace = { path = "src/code.txt", old = "second", new = "planted" }',
            ("second\n", "2nd\n"),
            (
                "bite 'deep fault' of gate 'slow' cannot be planted: src/code.txt no longer holds"
                " the text the fault replaces; write 'old' as the file has it now: 'second'"
            ),
        ),
        (
            'remove = ["bench/**"]',
            None,
            (
                "bite 'deep fault' of gate 'slow' cannot be planted: no file git sees matches"
                " bench/**; write the globs to match the collection as it is now"
            ),
        ),
    ],
    ids=["a patch whose context line was renamed", "a replace whose text is gone", "a remove"],
)
def test_a_change_that_breaks_a_tier_2_fault_is_red_before_any_gate_runs(
    tmp_path: Path,
    scratch: Path,
    *,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, tuple[str, str] | None, str],
) -> None:
    fault, edit, says = case
    root = deep(tmp_path, fault)
    assert project_bite.failures(root) == []
    if edit is None:
        (root / "bench/one.b").unlink()
    else:
        replaced(root, "src/code.txt", *edit)
    commit(root, "feat(core): an edit the fault leans on")
    assert project_bite.failures(root) == [f"{REGISTRY}: {says}"]
    assert [str(found) for found in conformance.check_bites(root)] == [f"{REGISTRY}: {says}"]
    assert prove(root, "--changed") == 1
    assert f"{REGISTRY}: {says}" in shown(capsys)
    assert list(scratch.iterdir()) == []


def test_the_check_reads_the_work_tree_as_git_sees_it(tmp_path: Path) -> None:
    root = deep(tmp_path, 'patch = "quality/bites/p.patch"')
    replaced(root, "src/code.txt", "first\n", "renamed\n")
    assert project_bite.failures(root) == [f"{REGISTRY}: {BROKEN}"]
    write(root, "quality/bites/p.patch", SECOND.replace(" first\n", " renamed\n"))
    assert project_bite.failures(root) == []
    git(root, "checkout", "-q", "--", ".")
    write(root, "src/new.txt", "planted here\n")
    swap = 'replace = { path = "src/new.txt", old = "here", new = "now" }'
    write(root, REGISTRY, bite("lint", WORD) + bite("tests", WORD) + bite("slow", "new", swap))
    assert project_bite.failures(root) == []
    write(root, ".gitignore", "ignored/\n*.secret\nsrc/new.txt\n")
    assert project_bite.failures(root) == [
        (
            f"{REGISTRY}: bite 'new' of gate 'slow' cannot be planted: src/new.txt is not a file"
            " git sees, and a fault plants only into what git sees; if the file moved, point"
            " 'path' at its new name, or else remove the bite and add one that plants"
        )
    ]


def test_a_fault_on_a_file_setup_makes_is_not_checked_and_says_so(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    swap = 'replace = { path = "src/made.txt", old = "made", new = "planted" }'
    root = deep(tmp_path, swap, setup="setup = [\"sh -c 'echo made > src/made.txt'\"]\n")
    assert project_bite.failures(root) == []
    replaced(root, "src/code.txt", "sixth\n", "sixth\nseventh\n")
    assert prove(root, "--changed") == 0
    assert shown(capsys).startswith(
        "bite: not checked: bite 'deep fault' of gate 'slow': nothing git sees is at src/made.txt,"
        " and the registry's `setup` may make it in the scratch copy; the full proof plants it\n"
    )
    replaced(root, REGISTRY, "setup = [\"sh -c 'echo made > src/made.txt'\"]\n", "")
    assert project_bite.failures(root) == [
        (
            f"{REGISTRY}: bite 'deep fault' of gate 'slow' cannot be planted: src/made.txt is not"
            " a file git sees, and a fault plants only into what git sees; if the file moved,"
            " point 'path' at its new name, or else remove the bite and add one that plants"
        )
    ]


SETUP = "setup = [\"sh -c 'echo made > src/made.txt'\"]\n"
MADE = "--- a/src/made.txt\n+++ b/src/made.txt\n@@ -1 +1 @@\n-made\n+planted\n"
NOT_CHECKED = (
    "bite 'deep fault' of gate 'slow': nothing git sees is at src/made.txt, and the registry's"
    " `setup` may make it in the scratch copy; the full proof plants it"
)


@pytest.mark.parametrize(
    "fault",
    [
        ('patch = "quality/bites/p.patch"', BROKEN),
        (
            (
                'replace = [{ path = "src/made.txt", old = "made", new = "planted" },'
                ' { path = "src/code.txt", old = "first", new = "planted" },'
                ' { path = "src/made.txt", old = "planted", new = "made" }]'
            ),
            (
                "bite 'deep fault' of gate 'slow' cannot be planted: src/code.txt no longer holds"
                " the text the fault replaces; write 'old' as the file has it now: 'first'"
            ),
        ),
    ],
    ids=["a patch", "a replace"],
)
def test_with_setup_every_part_of_a_fault_that_git_sees_is_still_checked(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], fault: tuple[str, str]
) -> None:
    text, says = fault
    root = deep(tmp_path, text, setup=SETUP)
    write(root, "quality/bites/p.patch", SECOND + MADE)
    commit(root, "test(bite): the fault reaches a file setup makes")
    assert project_bite.failures(root) == []
    conformance.run(root)
    assert f"not checked: {REGISTRY}: {NOT_CHECKED}\n" in capsys.readouterr().out
    replaced(root, "src/code.txt", "first\n", "renamed\n")
    commit(root, "feat(core): an edit the fault leans on")
    assert project_bite.failures(root) == [f"{REGISTRY}: {says}"]


@pytest.mark.parametrize(
    ("fault", "builds"),
    [
        ('patch = "quality/bites/p.patch"', 1),
        ('replace = { path = "src/code.txt", old = "second", new = "planted" }', 0),
    ],
    ids=["a patch fault", "no patch fault"],
)
def test_one_run_reads_the_tree_as_git_sees_it_at_most_once(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    capsys: pytest.CaptureFixture[str],
    fault: str,
    builds: int,
) -> None:
    built: list[Path] = []
    sees = project_bite.as_git_sees

    @contextmanager
    def counted(root: Path) -> Iterator[dict[str, str]]:
        built.append(root)
        with sees(root) as store:
            yield store

    monkeypatch.setattr(project_bite, "as_git_sees", counted)
    root = deep(tmp_path, fault)
    conformance.run(root)
    assert len(built) == builds, f"one conformance run built {len(built)} scratch indexes"
    built.clear()
    replaced(root, "src/code.txt", "sixth\n", "sixth\nseventh\n")
    assert prove(root, "--changed") == 0
    assert len(built) == builds, f"one bite gate run built {len(built)} scratch indexes"
    capsys.readouterr()


MOVED = "if the file moved, {}, or else remove the bite and add one that plants"


@pytest.mark.parametrize("setup", ["", SETUP], ids=["no setup", "a setup"])
@pytest.mark.parametrize(
    "fault",
    [
        (
            'patch = "quality/bites/p.patch"',
            "quality/bites/p.patch changes src/code.txt, which git does not see; "
            + MOVED.format("make the patch again against its new name"),
        ),
        (
            'replace = { path = "src/code.txt", old = "second", new = "planted" }',
            "src/code.txt is not a file git sees, and a fault plants only into what git sees; "
            + MOVED.format("point 'path' at its new name"),
        ),
        (
            'remove = ["bench/**"]',
            (
                "no file git sees matches bench/**; write the globs to match the collection as it"
                " is now"
            ),
        ),
    ],
    ids=["a patch", "a replace", "a remove"],
)
def test_a_change_that_moves_what_a_fault_reaches_is_red_and_says_what_to_do(
    tmp_path: Path, setup: str, fault: tuple[str, str]
) -> None:
    text, says = fault
    root = deep(tmp_path, text, setup=setup)
    git(root, "mv", "src/code.txt", "src/moved.txt")
    git(root, "mv", "bench", "benchmarks")
    commit(root, "refactor(core): move the code and the benchmarks")
    prefix = "bite 'deep fault' of gate 'slow' cannot be planted"
    assert project_bite.failures(root) == [f"{REGISTRY}: {prefix}: {says}"]


def test_a_patch_on_a_file_git_ignores_is_red_as_its_plant_is(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    fault = 'patch = "quality/bites/p.patch"'
    registry = bite("lint", "on an ignored file", fault) + bite("tests", WORD) + bite("slow", WORD)
    patch = SECOND.replace("src/code.txt", "src/made.secret")
    files = {"quality/bites/p.patch": patch, "src/made.secret": LINES}
    root = targeted(tmp_path, registry=registry, files=files)
    assert (root / "src/made.secret").is_file()
    assert project_bite.failures(root) == [
        f"{REGISTRY}: bite 'on an ignored file' of gate 'lint' cannot be planted: "
        "quality/bites/p.patch changes src/made.secret, which git does not see; "
        + MOVED.format("make the patch again against its new name")
    ]
    assert prove(root, "--gate", "lint") == 1
    assert "on an ignored file: THE FAULT WAS NOT PLANTED" in shown(capsys)
    assert list(scratch.iterdir()) == []


def test_a_change_that_reaches_a_tier_2_fault_says_its_plant_was_checked(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = deep(tmp_path, 'patch = "quality/bites/p.patch"')
    replaced(root, "src/code.txt", "sixth\n", "sixth\nseventh\n")
    assert prove(root, "--changed") == 0
    assert shown(capsys) == (
        "bite: a gate may have changed (src/code.txt)\n"
        "bite: slow: src/code.txt is changed by bite `deep fault`; a gate of tier 2, which a pull"
        " request does not prove, and each of its patch, replace and remove faults was checked"
        " to still plant\n" + NOTHING
    )
    assert list(scratch.iterdir()) == []


def test_a_changed_file_a_write_fault_plants_proves_that_bites_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    plant = 'write = { path = "src/t.txt", content = "planted\\n" }'
    registry = bite("lint", WORD) + bite("tests", "w", plant) + bite("slow", WORD)
    root = targeted(tmp_path, registry=registry, files={"src/t.txt": "one\n"})
    write(root, "src/t.txt", "two\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[0] == "bite: a gate may have changed (src/t.txt)"
    assert out[1] == "bite: tests: src/t.txt is changed by bite `w`"
    assert proved(out) == ["tests"]


def test_a_path_in_two_groups_takes_the_wider_one_and_defers(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    wide = COMMANDS_MANIFEST.replace('"scripts/lint.sh"]', '"scripts/lint.sh", "lint.cfg"]')
    inserts = with_reads("- lint: lint.cfg\n- tests: src/**\n")
    root = targeted(tmp_path, inserts=inserts, files={"guards/manifest.toml": wide})
    write(root, "lint.cfg", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg("lint.cfg changed, and no record says which gate runs it")
    assert proved(out) == []


def test_a_bullet_that_wraps_onto_a_second_line_reads_both_lines(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    reads = with_reads("- lint: other.cfg,\n  lint.cfg\n- tests: src/**\n")
    root = targeted(tmp_path, inserts=reads)
    write(root, "lint.cfg", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == "bite: lint: lint.cfg changed, and `lint` reads it"
    assert proved(out) == ["lint"]


def test_a_change_that_names_only_gates_with_no_bite_is_green_and_says_so(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    waiting = row("later", tool="later: code:listener")
    root = targeted(tmp_path, rows=GATE_ROWS + waiting)
    replaced(
        root,
        BINDING,
        "| later | later: code:listener | 0 |",
        "| later | later: code:listener | 1 |",
    )
    assert prove(root, "--changed") == 0
    assert shown(capsys).endswith(
        "bite: green: the gates the change affects have no bite; nothing to prove\n"
    )
    assert list(scratch.iterdir()) == []


def test_a_change_to_only_a_shipped_row_is_green_and_says_so(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    tool = "`ratchet` plugin `scripts/markers.py`"
    root = targeted(tmp_path, rows=GATE_ROWS + row("markers", tool=tool))
    replaced(root, BINDING, f"| markers | {tool} | 0 |", f"| markers | {tool} | 1 |")
    assert prove(root, "--changed") == 0
    assert shown(capsys).endswith(
        "bite: green: the gates the change affects have no bite; nothing to prove\n"
    )


def test_a_gate_chosen_outside_the_affected_set_is_green_under_changed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    replaced(root, BINDING, "| tests | a tool | 1 |", "| tests | a tool | 0 |")
    assert prove(root, "--changed", "--gate", "lint") == 0
    assert shown(capsys).endswith(
        "bite: green: the gates the change affects have no bite; nothing to prove\n"
    )


def test_a_change_to_the_justfile_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, rows=JUST_ROWS, files={"justfile": JUSTFILE})
    replaced(root, "justfile", "echo prepare", "echo prepared")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[0] == "bite: a gate may have changed (justfile)"
    assert out[1] == deferred_msg(
        "the justfile changed, and its recipes are code the proof cannot read"
    )
    assert proved(out) == []


def test_a_justfile_in_two_gate_groups_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    fitness = '[[group]]\nname = "fitness"\nreason = "A fitness test."\npaths = ["justfile"]\n'
    files = {"justfile": JUSTFILE, "guards/manifest.toml": COMMANDS_MANIFEST + fitness}
    root = targeted(tmp_path, rows=JUST_ROWS, files=files)
    replaced(root, "justfile", "echo finish", "echo finished")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg(
        "the justfile changed, and its recipes are code the proof cannot read"
    )
    assert proved(out) == []


def test_a_file_a_patch_fault_edits_proves_that_bites_gate(tmp_path: Path) -> None:
    root = patched(tmp_path)
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "src/code.txt") == {("tests", "by patch")}


def test_a_patch_fault_that_edits_a_file_with_a_space_in_its_name_is_targeted(
    tmp_path: Path,
) -> None:
    patch = PATCH_FILE + PATCH_FILE.replace("src/code.txt", "src/my code.txt")
    named = bite("tests", "by patch", 'patch = "quality/bites/p.patch"')
    registry = bite("lint", WORD) + named + bite("slow", WORD)
    files = {"quality/bites/p.patch": patch, "src/my code.txt": "clean\n"}
    root = targeted(tmp_path, registry=registry, files=files)
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "src/my code.txt") == {("tests", "by patch")}


def patch_targets(tmp_path: Path, patch: str) -> project_bite.Targets:
    named = bite("tests", "by patch", 'patch = "quality/bites/p.patch"')
    registry = bite("lint", WORD) + named + bite("slow", WORD)
    root = targeted(tmp_path, registry=registry, files={"quality/bites/p.patch": patch})
    return project_bite.fault_targets(root, "main")


def named_by(targets: project_bite.Targets, *paths: str) -> None:
    for path in paths:
        assert project_bite.targeted_by(targets, path) == {("tests", "by patch")}, path


def test_a_patch_fault_that_renames_a_file_is_targeted_by_both_names(tmp_path: Path) -> None:
    patch = (
        "diff --git a/old name.txt b/new name.txt\nsimilarity index 100%\n"
        "rename from old name.txt\nrename to new name.txt\n"
    )
    targets = patch_targets(tmp_path, patch)
    named_by(targets, "old name.txt", "new name.txt")
    assert project_bite.targeted_by(targets, "other.txt") == set()


def test_a_patch_fault_that_edits_a_file_with_a_non_ascii_name_is_targeted(
    tmp_path: Path,
) -> None:
    quoted = '"%s/src/caf\\303\\251.txt"'
    patch = PATCH_FILE.replace("a/src/code.txt", quoted % "a").replace(
        "b/src/code.txt", quoted % "b"
    )
    named_by(patch_targets(tmp_path, patch), "src/caf\u00e9.txt")


def test_a_patch_fault_that_only_changes_a_mode_is_targeted(tmp_path: Path) -> None:
    patch = "diff --git a/src/code.txt b/src/code.txt\nold mode 100644\nnew mode 100755\n"
    named_by(patch_targets(tmp_path, patch), "src/code.txt")


def test_a_patch_fault_written_with_mnemonic_prefixes_is_targeted(tmp_path: Path) -> None:
    patch = PATCH_FILE.replace("--- a/", "--- i/").replace("+++ b/", "+++ w/")
    named_by(patch_targets(tmp_path, patch), "src/code.txt")


def test_a_fault_target_with_glob_characters_in_its_name_is_matched_literally(
    tmp_path: Path,
) -> None:
    fault = 'replace = { path = "src/[id].txt", old = "clean", new = "planted" }'
    registry = bite("lint", WORD, fault) + bite("tests", WORD) + bite("slow", WORD)
    root = targeted(tmp_path, registry=registry, files={"src/[id].txt": "clean\n"})
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "src/[id].txt") == {("lint", WORD)}
    assert project_bite.targeted_by(targets, "src/i.txt") == set()


@pytest.mark.parametrize("path", [".gitignore", "src/.gitattributes"])
def test_a_change_to_an_ignore_file_at_any_depth_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], path: str
) -> None:
    root = targeted(tmp_path)
    write(root, path, "ignored/\n*.secret\n" + "build/\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg(
        f"{path} changed, and the proof reads the ignore rules when it plants a fault"
    )
    assert proved(out) == []


def test_a_patch_git_cannot_read_adds_its_gate_to_any_change(tmp_path: Path) -> None:
    named = bite("tests", "by patch", 'patch = "quality/bites/p.patch"')
    registry = bite("lint", WORD) + named + bite("slow", WORD)
    root = targeted(tmp_path, registry=registry, files={"quality/bites/p.patch": "garbage\n"})
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "anything/at/all.txt") == {("tests", "by patch")}


def test_a_tool_config_path_no_bullet_names_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, inserts=with_reads("- lint: src/**\n- tests: src/**\n"))
    write(root, "lint.cfg", "changed\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg("lint.cfg changed, and no bullet names it")
    assert proved(out) == []


def test_a_file_a_replace_fault_edits_proves_that_bites_gate(tmp_path: Path) -> None:
    swapped = bite(
        "tests", "swapped", 'replace = { path = "src/code.txt", old = "clean", new = "planted" }'
    )
    root = targeted(tmp_path, registry=bite("lint", WORD) + swapped + bite("slow", WORD))
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "src/code.txt") == {("tests", "swapped")}


def test_a_registry_added_by_the_change_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", GATES, None, rows=GATE_ROWS)
    write(root, "guards/manifest.toml", COMMANDS_MANIFEST)
    commit(root, "feat(core): a manifest")
    branch(root)
    write(root, REGISTRY, registry_of())
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == deferred_msg(f"{REGISTRY} was added, removed or does not parse")
    assert proved(out) == []


def test_a_patch_fault_whose_file_is_absent_names_no_path(tmp_path: Path) -> None:
    named = bite("tests", "by patch", 'patch = "quality/bites/missing.patch"')
    root = targeted(tmp_path, registry=bite("lint", WORD) + named + bite("slow", WORD))
    assert (
        project_bite.targeted_by(project_bite.fault_targets(root, "main"), "src/code.txt") == set()
    )


def test_a_removed_file_a_remove_fault_covers_proves_that_bites_gate(tmp_path: Path) -> None:
    emptied = bite("tests", "empty", 'remove = ["tests/*.t"]', expect="no test")
    root = targeted(tmp_path, registry=bite("lint", WORD) + emptied + bite("slow", WORD))
    (root / "tests/one.t").unlink()
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "tests/one.t") == {("tests", "empty")}
    touched = project_bite.gate_paths_changed(root, "main")
    assert [t.path for t in touched or []] == ["tests/one.t"]


def test_a_gate_dropped_by_gate_does_not_hide_a_registry_gap_under_changed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, registry=bite("lint", WORD) + bite("slow", WORD))
    replaced(root, BINDING, "| tests | a tool | 1 |", "| tests | a tool | 0 |")
    assert prove(root, "--changed", "--gate", "lint") == 1
    assert "gate 'tests' (tests) is bound to a tool and no [[bite]]" in shown(capsys)


def owe_what_conformance_finds(root: Path, *, keep: Callable[[str], bool]) -> None:
    bites = conformance.rule_of(conformance.check_bites)
    keys = [replace(found, rule=bites).key() for found in conformance.check_bites(root)]
    entries = [
        owed.Entry(path, rule, problem, "0.13.1") for rule, path, problem in keys if keep(problem)
    ]
    write(root, str(owed.LEDGER), owed.render(entries))


def upgraded(tmp_path: Path) -> Path:
    root = targeted(tmp_path, registry=bite("lint", WORD))
    replaced(root, BINDING, "| lint | a tool | 0 |", "| lint | a newer tool | 0 |")
    return root


TESTS_GAP = "gate 'tests' (tests) is bound to a tool and no [[bite]] plants a fault for it"
SLOW_GAP = "gate 'slow' (slow) is bound to a tool and no [[bite]] plants a fault for it"


def test_a_gap_an_upgrade_owes_is_excused_named_and_the_rest_is_proven(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = upgraded(tmp_path)
    owe_what_conformance_finds(root, keep=lambda _: True)
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[:3] == [
        f"bite: owed: {REGISTRY}: {TESTS_GAP}",
        f"bite: owed: {REGISTRY}: {SLOW_GAP}",
        f"bite: 2 gaps owed since 0.13.1, listed in {owed.LEDGER}",
    ]
    assert proved(out) == ["lint"]
    assert out[-1].startswith("bite: green: 1 of 1 faults bit")


def test_a_gap_no_entry_owes_is_still_red_beside_one_that_is_owed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = upgraded(tmp_path)
    owe_what_conformance_finds(root, keep=lambda problem: problem == TESTS_GAP)
    assert prove(root, "--changed") == 1
    assert shown(capsys).splitlines() == [
        f"bite: owed: {REGISTRY}: {TESTS_GAP}",
        f"bite: 1 gap owed since 0.13.1, listed in {owed.LEDGER}",
        f"{REGISTRY}: {SLOW_GAP}",
        "bite: red",
    ]


def test_a_ledger_that_does_not_parse_excuses_nothing_and_is_red(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = upgraded(tmp_path)
    write(root, str(owed.LEDGER), "[[owed]\n")
    assert prove(root, "--changed") == 1
    out = shown(capsys).splitlines()
    assert out[0].startswith(f"{owed.LEDGER}: does not parse")
    assert out[1:] == [f"{REGISTRY}: {TESTS_GAP}", f"{REGISTRY}: {SLOW_GAP}", "bite: red"]


def test_a_ledger_that_does_not_parse_is_not_red_in_a_bite_gate_with_nothing_to_excuse(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    write(root, str(owed.LEDGER), "[[owed]\n")
    assert prove(root, "--gate", "lint") == 0
    assert "does not parse" not in shown(capsys)


def test_a_pull_request_with_nothing_to_compare_with_is_deferred(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", WORD))
    assert prove(root, "--changed") == 0
    out = shown(capsys)
    assert "bite: a gate may have changed (no merge base)\n" in out
    assert deferred_msg("there is no merge base to compare with") + "\n" in out
    assert out.endswith(NOTHING)


def test_the_flag_proves_every_gate_of_tiers_0_and_1_on_a_branch_with_no_gate_change(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    write(root, "src/more.txt", "product code\n")
    assert prove(root, "--pull-request-gates") == 0
    out = shown(capsys).splitlines()
    assert proved(out) == ["lint", "tests"]
    assert not any(line.startswith("bite: fallback") for line in out)


def test_the_flag_and_changed_together_are_refused(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path)
    with pytest.raises(SystemExit) as stop:
        prove(root, "--changed", "--pull-request-gates")
    assert stop.value.code == 2
    assert "--changed and --pull-request-gates" in capsys.readouterr().err
    assert list(scratch.iterdir()) == []


def test_a_bite_of_the_gate_that_runs_the_bites_is_refused(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    monkeypatch.setenv(project_bite.BITING, "1")
    assert prove(root) == 1
    assert shown(capsys) == ("a bite cannot plant a fault for the gate that runs it\nbite: red\n")


def test_a_gate_in_the_copy_judges_the_copy_and_knows_it_is_being_bitten(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    gates = {
        "env": 'test -z "$GIT_DIR$GIT_INDEX_FILE$VIRTUAL_ENV" && test "$RATCHET_BITING" = 1 || '
        f"exit 1\n{LINT}"
    }
    root = project(tmp_path / "repo", gates, bite("env", "a planted word"))
    monkeypatch.setenv("VIRTUAL_ENV", str(root / ".venv"))
    assert prove(root) == 0
    assert "bite: env: a planted word: bites" in shown(capsys)


def lanes() -> list[threading.Thread]:
    return [thread for thread in threading.enumerate() if thread.name.startswith("bite-lane")]


@pytest.mark.parametrize("receiver", ["the main thread", "a lane's thread"])
def test_an_interrupt_stops_the_gates_promptly_whichever_thread_receives_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], receiver: str
) -> None:
    started, stopped = tmp_path / "started", tmp_path / "stopped"
    until = int(time.time()) + 60
    slow = (
        f"trap 'echo ended by the runner > {stopped}; exit 143' TERM\n"
        f'while [ "$(date +%s)" -lt {until} ]; do touch {started}; sleep 0.05; done'
    )
    registry = bite("slow", "a planted word") + bite("next", "a planted word")
    root = project(tmp_path / "repo", {"slow": slow, "next": LINT}, registry)
    sent: list[float] = []

    def interrupt() -> None:
        while not started.exists():
            time.sleep(0.01)
        target = threading.main_thread() if receiver == "the main thread" else lanes()[0]
        sent.append(time.monotonic())
        signal.pthread_kill(target.ident or 0, signal.SIGTERM)

    threading.Thread(target=interrupt, daemon=True).start()
    assert prove(root) == 128 + 15
    assert time.monotonic() - sent[0] < STOPS_WITHIN
    out = shown(capsys)
    assert out.endswith("bite: red: interrupted by signal 15\n")
    assert "bite: next" not in out
    assert stopped.read_text(encoding="utf-8") == "ended by the runner\n"
    assert lanes() == []
    assert list((tmp_path / "scratch").iterdir()) == []


def test_after_an_interrupt_the_gate_it_stopped_runs_no_other_bite_and_prints_no_verdict(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    started = tmp_path / "started"
    registry = "".join(bite("slow", f"bite {n}") for n in range(1000))
    until = int(time.time()) + 60
    slow = (
        f'[ "$(date +%s)" -ge {until} ] && exit 1\ntouch {started}\n'
        f'while [ "$(date +%s)" -lt {until} ]; do sleep 0.05; done'
    )
    root = project(tmp_path / "repo", {"slow": slow}, registry)
    sent: list[float] = []

    def interrupt() -> None:
        while not started.exists():
            time.sleep(0.01)
        sent.append(time.monotonic())
        signal.pthread_kill(threading.main_thread().ident or 0, signal.SIGTERM)

    threading.Thread(target=interrupt, daemon=True).start()
    assert prove(root) == 128 + 15
    assert time.monotonic() - sent[0] < STOPS_WITHIN
    assert shown(capsys) == "bite: red: interrupted by signal 15\n"


def test_an_interrupt_while_the_lanes_start_waits_for_every_lane_before_the_copies_go(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    gates = {"one": LINT, "two": LINT}
    registry = bite("one", "a planted word") + bite("two", "a planted word")
    root = project(tmp_path / "repo", gates, registry)
    start = threading.Thread.start

    def start_then_interrupt(thread: threading.Thread) -> None:
        start(thread)
        if thread.name.startswith("bite-lane") and len(lanes()) == 2:
            signal.raise_signal(signal.SIGTERM)

    monkeypatch.setattr(threading.Thread, "start", start_then_interrupt)
    assert prove(root, "--jobs", "2") == 128 + 15
    assert shown(capsys).endswith("bite: red: interrupted by signal 15\n")
    assert lanes() == []
    assert list((tmp_path / "scratch").iterdir()) == []


def test_what_a_gate_leaves_running_ends_with_it_and_cannot_hold_the_run_open(
    tmp_path: Path,
) -> None:
    forked = tmp_path / "forked"
    ran = project_bite.Shell().run(
        ["sh", "-c", f"sleep 60 & echo $! > {forked}; echo done"], tmp_path
    )
    assert ran[:2] == (0, f"done\nbite: {gatelib.LEFT_RUNNING}\n")
    assert gone(int(forked.read_text()))
    assert project_bite.Shell().run(["sh", "-c", "echo tidy"], tmp_path)[:2] == (0, "tidy\n")


def test_the_first_copy_is_set_up_alone_so_the_others_find_what_it_cached(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("RATCHET_JOBS", raising=False)
    log = tmp_path / "setups"
    setup = f"sh -c 'echo + >> {log}; sleep 0.2; echo - >> {log}'"
    gates = dict.fromkeys(("one", "two", "three"), LINT)
    registry = f'setup = ["{setup}"]\n' + "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root, "--jobs", "3") == 0
    assert shown(capsys).count(": bites\n") == 3
    lines = log.read_text(encoding="utf-8").split()
    assert lines[:2] == ["+", "-"]
    assert sorted(lines) == ["+"] * 3 + ["-"] * 3


def test_in_a_copy_the_change_is_what_the_tree_holds_beyond_head(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "changed": "git symbolic-ref -q HEAD && exit 1\n"
        'test "$(git merge-base HEAD main)" = "$(git rev-parse HEAD)" || exit 1\n'
        'test "$(git merge-base HEAD origin/main)" = "$(git rev-parse HEAD)" || exit 1\n'
        'git status --porcelain | grep -q _bite && echo "L001 the fault is the change" && exit 1\n'
        "exit 0"
    }
    root = project(tmp_path / "repo", gates, bite("changed", "a planted word"))
    git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
    branch(root)
    write(root, "src/more.txt", "the feature\n")
    commit(root, "feat(core): more")
    assert prove(root) == 0
    assert "bite: changed: a planted word: bites" in shown(capsys)
    assert git(root, "rev-parse", "--abbrev-ref", "HEAD") == "change"
    assert git(root, "rev-parse", "main") != git(root, "rev-parse", "HEAD")


def test_the_adoption_proves_nothing_on_a_pull_request_since_tier_2_proves_it_whole(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(tmp_path / "repo")
    branch(root, "adopt")
    project_files = project(tmp_path / "other", {"lint": LINT}, bite("lint", "a planted word"))
    for path in ("docs/process/binding.md", "gate", "quality/bites.toml", "src/code.txt"):
        write(root, path, (project_files / path).read_text(encoding="utf-8"))
    assert prove(root, "--changed") == 0
    assert shown(capsys) == (
        "bite: green: this change is the adoption, whose base holds no binding; nothing is"
        " proven here, and `bite-all` proves every gate in tier 2\n"
    )
    assert list(scratch.iterdir()) == []
    assert prove(root) == 0


def test_a_stopped_shell_runs_nothing_more(tmp_path: Path) -> None:
    shell = project_bite.Shell()
    assert shell.run(["sh", "-c", "echo out; echo err >&2; exit 4"], tmp_path)[:2] == (
        4,
        "out\nerr\n",
    )
    shell.stop()
    assert shell.run(["sh", "-c", "exit 0"], tmp_path)[:2] == (130, "stopped")


def test_each_verdict_line_ends_with_its_wall_time_and_lane(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(
        tmp_path / "repo", {"lint": f"sleep 0.2; {LINT}"}, bite("lint", "a planted word")
    )
    assert prove(root) == 0
    line = capsys.readouterr().out.splitlines()[1]
    match = re.fullmatch(r"bite: lint: a planted word: bites \((\d+\.\d)s, lane 0\)", line)
    assert match is not None
    assert float(match[1]) >= 0.4


def test_a_lane_is_named_on_the_lines_of_its_gates(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = dict.fromkeys(("one", "two"), f"sleep 0.3; {LINT}")
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "2"]) == 0
    lanes = set(re.findall(r"lane (\d)\)", capsys.readouterr().out))
    assert lanes == {"0", "1"}


def logged(name: str, partner: str = "", patience: int = 40) -> str:
    meet = (
        f'if [ ! -e "$MARK/{name}" ]; then touch "$MARK/{name}"; n=0;'
        f' while [ ! -e "$MARK/{partner}" ] && [ "$n" -lt {patience} ];'
        " do sleep 0.05; n=$((n+1)); done; fi"
    )
    mark = meet if partner else f'touch "$MARK/{name}"'
    return (
        f'printf "+ {name} %s\\n" "${{RATCHET_JOBS:-unset}}" >> "$LOG"\n{mark}\n'
        f'printf "%s\\n" "- {name}" >> "$LOG"\n{LINT}'
    )


def ran_with(log: Path) -> tuple[set[frozenset[str]], dict[str, set[str]]]:
    running: set[str] = set()
    met: set[frozenset[str]] = set()
    told: dict[str, set[str]] = {}
    for line in log.read_text().splitlines():
        sign, name, *jobs = line.split()
        if sign == "-":
            running.discard(name)
            continue
        met.update(frozenset((name, other)) for other in running)
        running.add(name)
        told.setdefault(name, set()).update(jobs)
    return met, told


SCHEDULED = {
    "timed": logged("timed", "free"),
    "first": logged("first", "second"),
    "second": logged("second", "first"),
    "free": logged("free"),
    "other": logged("other"),
}
SCHEDULE = "- Apart: `first second`\n- Alone: `timed`\n"


@pytest.fixture
def scheduled(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path]:
    log, mark = tmp_path / "log", tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(log))
    monkeypatch.setenv("MARK", str(mark))
    monkeypatch.setenv("RATCHET_JOBS", "8")
    registry = "".join(bite(name, "a planted word") for name in SCHEDULED)
    return project(tmp_path / "repo", SCHEDULED, registry, speed=SCHEDULE), log


def kept_apart(met: set[frozenset[str]]) -> None:
    assert frozenset(("first", "second")) not in met, "two gates stated apart ran at once"
    beside = sorted(other for pair in met if "timed" in pair for other in pair - {"timed"})
    assert beside == [], f"the alone gate ran beside {beside}"


@pytest.mark.parametrize(
    "case",
    [
        ("4", 16, "0123", "4", "4"),
        ("8", 16, "0123", "4", "8"),
        ("12", 16, "0123", "4", "12"),
        ("1", 16, "0123", "1", "1"),
        ("16", 6, "0123", "1", "16"),
        ("4", 2, "0123", "1", "4"),
    ],
)
def test_the_proof_s_lanes_keep_the_binding_s_schedule_and_each_is_told_its_share_of_the_cores(
    scheduled: tuple[Path, Path],
    *,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, int, str, str, str],
) -> None:
    cap, cores, lanes, each, alone = case
    root, log = scheduled
    monkeypatch.setenv("RATCHET_JOBS", cap)
    monkeypatch.setattr(project_bite.os, "cpu_count", lambda: cores)
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "4"]) == 0
    assert set(re.findall(r"lane (\d)\)", capsys.readouterr().out)) <= set(lanes)
    met, told = ran_with(log)
    kept_apart(met)
    shares = {name: {each} for name in ("first", "second", "free", "other")}
    assert told == {**shares, "timed": {alone}}


@pytest.mark.parametrize("cores", [2, 16])
@pytest.mark.parametrize("cap", range(1, 17))
def test_a_cap_runs_as_many_lanes_as_before_and_each_is_told_the_cores_they_share(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, cap: int, cores: int
) -> None:
    told: list[tuple[str, int]] = []
    made: list[Path] = []

    class Lane:
        def prove(self, row: project_bite.Row, _bites: object, *, jobs: int) -> Iterator[object]:
            told.append((row.gate, jobs))
            return iter(())

    def copy(_root: Path, path: Path, **_options: object) -> Lane:
        made.append(path)
        return Lane()

    monkeypatch.setenv("RATCHET_JOBS", str(cap))
    monkeypatch.setattr(project_bite.os, "cpu_count", lambda: cores)
    monkeypatch.setattr(project_bite, "make_copy", copy)
    gates = dict.fromkeys(("one", "two", "three", "four", "five", "timed"), LINT)
    root = project(tmp_path / "repo", gates, None, speed="- Alone: `timed`\n")
    tasks = [(project_bite.Row("q", "t", "1", f"gate {name}"), []) for name in gates]
    lanes = min(project_bite.MAX_LANES, cap)
    project_bite.run_lanes(root, None, tasks, lanes=lanes, limit=1.0)  # type: ignore[arg-type]
    assert len(made) == lanes, f"cap {cap}: {len(made)} lanes where {lanes} ran before"
    share = max(1, min(cap, cores // lanes))
    assert sorted(told) == sorted(
        [*((name, share) for name in gates if name != "timed"), ("timed", cap)]
    )


def test_on_two_cores_a_cap_of_8_runs_the_4_lanes_main_ran_and_tells_each_gate_1(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    log, mark = tmp_path / "log", tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(log))
    monkeypatch.setenv("MARK", str(mark))
    monkeypatch.setenv("RATCHET_JOBS", "8")
    monkeypatch.setattr(project_bite.os, "cpu_count", lambda: 2)
    made: list[object] = []
    real = project_bite.make_copy

    def copy(root: Path, path: Path, **options: object) -> object:
        made.append(path.name)
        return real(root, path, **options)  # type: ignore[arg-type]

    monkeypatch.setattr(project_bite, "make_copy", copy)
    gates = {name: logged(name) for name in ("one", "two", "three", "four")}
    root = project(
        tmp_path / "repo", gates, "".join(bite(name, "a planted word") for name in gates)
    )
    assert project_bite.main(["project_bite.py", "--root", str(root)]) == 0
    assert len(made) == 4, f"the proof ran {made} where main ran 4 lanes on two cores"
    assert ran_with(log)[1] == {name: {"1"} for name in gates}


HOLDER = (
    'touch "$MARK/holder.on"; n=0;'
    ' while [ ! -e "$MARK/user.seen" ] && [ "$n" -lt 10 ]; do sleep 0.05; n=$((n+1)); done;'
    f' rm -f "$MARK/holder.on"\n{LINT}'
)
USER = (
    'touch "$MARK/user.seen"; n=0;'
    ' while [ "$n" -lt 10 ]; do'
    ' if [ -e "$MARK/holder.on" ]; then echo "the port is in use"; exit 1; fi;'
    f" sleep 0.05; n=$((n+1)); done\n{LINT}"
)
RECIPES = (
    'run := "python3 plugin/scripts/parallel.py --runner just --jobs " + num_cpus()\n\n'
    "check:\n    {{{{run}}}} {flags} -- holder user one two\n"
)


KEPT = [
    *((flags, lanes, "") for lanes in "1248" for flags in ("--serial holder user", "--alone user")),
    ("--serial holder user", "4", "- Apart: none\n- Alone: `one`\n"),
    ("--alone user", "4", "- Apart: `one two`\n- Alone: none\n"),
]


@pytest.mark.parametrize(
    "case", [pytest.param(case, marks=pytest.mark.shard_slot(n + 3)) for n, case in enumerate(KEPT)]
)
def test_the_proof_keeps_what_the_recipes_pass_the_runner_with_or_without_a_line_in_the_binding(
    tmp_path: Path,
    *,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, str, str],
) -> None:
    flags, lanes, speed = case
    mark = tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("MARK", str(mark))
    gates = {"holder": HOLDER, "user": USER, "one": LINT, "two": LINT}
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry, speed=speed)
    write(root, "justfile", RECIPES.format(flags=flags))
    commit(root, "recipes")
    code = project_bite.main(["project_bite.py", "--root", str(root), "--jobs", lanes])
    out = shown(capsys)
    assert code == 0, out
    assert "bite: user: a planted word: bites\n" in out
    assert "cannot read" not in out


def test_a_recipe_that_passes_the_runner_what_the_proof_cannot_read_is_named(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    recipes = "check *args:\n    python3 scripts/parallel.py {{args}} -- lint\n\nlint:\n    true\n"
    write(root, "justfile", recipes)
    commit(root, "recipes")
    assert prove(root) == 0
    assert (
        "bite: the check recipe passes parallel.py {{ args }}, which the proof cannot read as"
        " text, so its lanes run `lint` each with nothing beside it; pass the runner its schedule"
        " flags as text to let them share the machine"
    ) in shown(capsys).splitlines()


SHELL_FLAGS = [
    (words, lanes)
    for words in ("$FLAGS", "${FLAGS}", "`cat apart.txt`", "$(cat apart.txt)", '"$(cat apart.txt)"')
    for lanes in "24"
]


@pytest.mark.parametrize(
    "case",
    [
        pytest.param(case, marks=pytest.mark.shard_slot(n + 3 + len(KEPT)))
        for n, case in enumerate(SHELL_FLAGS)
    ],
)
def test_a_recipe_that_hands_the_runner_its_flags_through_the_shell_runs_its_gates_alone(
    tmp_path: Path,
    *,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, str],
) -> None:
    words, lanes = case
    mark = tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("MARK", str(mark))
    gates = {"holder": HOLDER, "user": USER, "one": LINT, "two": LINT}
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    write(root, "apart.txt", "--serial holder user\n")
    write(root, "justfile", RECIPES.format(flags=words))
    commit(root, "recipes")
    code = project_bite.main(["project_bite.py", "--root", str(root), "--jobs", lanes])
    out = shown(capsys)
    assert code == 0, out
    assert "bite: user: a planted word: bites\n" in out
    said = project_bite.UNREAD.format(
        recipe="check", words=words.strip('"'), gates="`holder` `user` `one` `two`"
    )
    assert f"{said}\n" in out


ORDINARY = [
    ('--jobs "${RATCHET_JOBS:-4}"', "--jobs ${RATCHET_JOBS:-4}"),
    ('--report "$PWD/t.jsonl"', ""),
    ("--runner 'sh -c \"just $0\"'", ""),
]


@pytest.mark.parametrize(
    "case",
    [
        pytest.param(case, marks=pytest.mark.shard_slot(n + 3 + len(KEPT) + len(SHELL_FLAGS)))
        for n, case in enumerate(ORDINARY)
    ],
)
def test_a_recipe_that_passes_the_runner_an_ordinary_quoted_word_runs_its_gates_side_by_side(
    tmp_path: Path,
    *,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, str],
) -> None:
    words, jobs = case
    log, mark = tmp_path / "log", tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(log))
    monkeypatch.setenv("MARK", str(mark))
    gates = {"one": logged("one", "two"), "two": logged("two", "one")}
    root = project(
        tmp_path / "repo", gates, "".join(bite(name, "a planted word") for name in gates)
    )
    write(root, "justfile", f"check:\n    python3 scripts/parallel.py {words} -- one two\n")
    commit(root, "recipes")
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "2"]) == 0
    met, _ = ran_with(log)
    assert frozenset(("one", "two")) in met, "the recipe's gates ran one after another"
    out = shown(capsys)
    assert "cannot read as text" not in out
    said = project_bite.ASSUMED.format(recipe="check", words=jobs)
    assert (f"{said}\n" in out) is bool(jobs)


UNREAD_GATES = [
    ("{{run}} $FLAGS -- timed", {"timed"}),
    ("{{run}} $FLAGS --serial first second -- $GATES", set(SCHEDULED)),
]


@pytest.mark.parametrize("case", UNREAD_GATES)
def test_an_unread_recipe_s_gates_never_run_beside_another_gate(
    tmp_path: Path,
    *,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, set[str]],
) -> None:
    line, strict = case
    log, mark = tmp_path / "log", tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(log))
    monkeypatch.setenv("MARK", str(mark))
    gates = {**SCHEDULED, "first": logged("first", "free"), "free": logged("free", "timed")}
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    write(root, "justfile", f'run := "python3 scripts/parallel.py"\n\ncheck:\n    {line}\n')
    commit(root, "recipes")
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "4"]) == 0
    met, _ = ran_with(log)
    assert not [pair for pair in met if pair & strict], f"{sorted(map(sorted, met))} ran at once"
    assert bool(met) is (strict != set(gates)), "the other gates share the lanes"
    every = "every gate" if strict == set(gates) else "`timed`"
    assert f"so its lanes run {every} each with nothing beside it" in shown(capsys)


def test_a_helper_recipe_passing_shell_arrays_after_double_dash_keeps_bite_lanes_parallel(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    log, mark = tmp_path / "log", tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(log))
    monkeypatch.setenv("MARK", str(mark))
    gates = {
        "first": logged("first", "free"),
        "second": logged("second", "first"),
        "free": logged("free", "first"),
        "other": logged("other", "free"),
    }
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    recipes = (
        'run := "python3 scripts/parallel.py"\n\n'
        "tier0-staged:\n"
        "    gates=(first second)\n"
        '    {{run}} --serial first second -- "${gates[@]}"\n\n'
        "_rest:\n"
        "    rest=(free other)\n"
        '    {{run}} -- "${rest[@]}"\n'
    )
    write(root, "justfile", recipes)
    commit(root, "helper recipes")
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "4"]) == 0
    met, _ = ran_with(log)
    assert frozenset(("first", "second")) not in met, "apart gates from --serial ran at once"
    assert frozenset(("first", "free")) in met, "parallel bite lanes were serialized"
    assert "cannot read as text" not in shown(capsys)


def test_check_keeps_the_schedule_the_proof_reads_from_the_same_binding(
    scheduled: tuple[Path, Path],
) -> None:
    root, log = scheduled
    command = ["parallel.py", "--runner", "sh gate", "--root", str(root), "--jobs", "4"]
    assert parallel.main([*command, "--", *SCHEDULED]) == 0
    met, _ = ran_with(log)
    kept_apart(met)
    statement = schedule.stated((root / gatelib.BINDING).read_text())
    assert all(statement.beside(*pair) for pair in met)


def test_a_red_before_its_fault_beside_another_lane_names_what_ran_beside_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    mark = tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(tmp_path / "log"))
    monkeypatch.setenv("MARK", str(mark))
    gates = {
        "broken": f"{logged('broken', 'partner', 600)}\necho broken; exit 1",
        "partner": logged("partner", "broken", 600),
    }
    registry = "".join(bite(name, "a planted word") for name in gates)
    root = project(tmp_path / "repo", gates, registry)
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "2"]) == 1
    out = shown(capsys)
    assert "bite: broken: a planted word: RED BEFORE THE FAULT\n" in out
    assert f"  {project_bite.BESIDE.format(gates='partner', gate='broken')}\n" in out
    assert "bite: partner: a planted word: bites\n" in out


def test_only_a_verdict_a_neighbour_could_cause_names_the_gates_beside_it() -> None:
    (planted,) = project_bite.read_registry(bite("lint", "a planted word"))[0].bites
    note = project_bite.BESIDE.format(gates="e2e, load", gate="lint")
    neighbour = {
        "RED BEFORE THE FAULT",
        "COULD NOT JUDGE BEFORE THE FAULT (exit 3)",
        "COULD NOT JUDGE (exit 3)",
        "RED FOR ANOTHER REASON",
        "NOT PROVEN",
        "TIMED OUT",
    }
    for verdict in project_bite.Verdict:
        lines = project_bite.Outcome(planted, verdict, "why", beside=("e2e", "load")).lines()
        assert (note in lines) is (verdict.value in neighbour), verdict
    assert note not in project_bite.Outcome(planted, project_bite.Verdict.RED_BEFORE).lines()


@pytest.mark.parametrize(
    "gate",
    [
        pytest.param("sleep 5; exit 0", id="green"),
        pytest.param("sleep 5; echo L001; exit 1", id="red with the words"),
        pytest.param("sleep 5; exit 1", id="red"),
    ],
)
def test_a_gate_ended_by_the_time_limit_is_timed_out_whatever_its_exit_code_would_say(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], gate: str
) -> None:
    root = project(tmp_path / "repo", {"lint": gate}, bite("lint", "a planted word"))
    assert prove(root, "--limit", "0.5") == 1
    out = shown(capsys)
    assert "bite: lint: a planted word: TIMED OUT\n" in out
    assert "bite: timed out after 0.5s" in out
    assert "bite: red: 0 of 1 faults bit" in out


def ceilings(**keys: float) -> str:
    return "[ceilings.seconds]\n" + "".join(f"{key} = {value}\n" for key, value in keys.items())


def limited_project(tmp_path: Path, tier: str, thresholds: str) -> Path:
    root = project(
        tmp_path / "repo",
        {"lint": f"sleep 3; {LINT}"},
        bite("lint", "a planted word"),
        rows=row("lint", tier),
    )
    write(root, "quality/thresholds.toml", thresholds)
    commit(root, "thresholds")
    return root


def test_a_tier_or_gate_ceiling_far_below_a_cold_run_never_limits_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = limited_project(tmp_path, "0", ceilings(lint=0.5, tier0=0.5, tier1=0.5))
    assert prove(root) == 0
    out = shown(capsys)
    assert "bite: lint: a planted word: bites" in out
    assert "timed out" not in out


def test_the_bite_run_ceiling_limits_every_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = limited_project(tmp_path, "1", ceilings(**{"bite-run": 0.5}))
    assert prove(root) == 1
    assert "bite: timed out after 0.5s" in shown(capsys)


def test_the_limit_flag_overrides_the_bite_run_ceiling(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = limited_project(tmp_path, "1", ceilings(**{"bite-run": 60}))
    assert prove(root, "--limit", "0.5") == 1
    assert "bite: timed out after 0.5s" in shown(capsys)


def test_with_no_ceiling_at_all_a_run_is_limited_to_the_default(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    limits: set[float | None] = set()
    run = project_bite.Shell.run

    def watch(*args: object, **kwargs: int) -> project_bite.Run:
        limits.add(args[3])  # type: ignore[arg-type]
        return run(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(project_bite.Shell, "run", watch)
    assert prove(root) == 0
    assert limits == {900.0}


def test_a_run_ended_by_the_limit_has_an_integer_code_and_says_it_timed_out(
    tmp_path: Path,
) -> None:
    ran = project_bite.Shell().run(["sleep", "5"], tmp_path, 0.3)
    assert isinstance(ran.code, int)
    assert ran.timed_out


def test_a_process_that_left_the_group_holding_the_output_cannot_hold_the_run_past_the_limit(
    tmp_path: Path,
) -> None:
    started = time.monotonic()
    ran = project_bite.Shell().run(["sh", "-c", "setsid sleep 6 & sleep 30"], tmp_path, 0.3)
    assert ran.timed_out
    assert time.monotonic() - started < 4


def test_the_proof_names_the_limit_in_use_first(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    assert prove(root) == 0
    assert capsys.readouterr().out.splitlines()[0] == (
        "bite: limit: 900s a run; no `bite-run` in quality/thresholds.toml"
    )
    write(root, "quality/thresholds.toml", ceilings(tier0=60, **{"bite-run": 600}))
    commit(root, "thresholds")
    assert prove(root) == 0
    assert capsys.readouterr().out.splitlines()[0] == (
        "bite: limit: 600s a run, `bite-run` in quality/thresholds.toml"
    )
    assert prove(root, "--limit", "30") == 0
    assert capsys.readouterr().out.splitlines()[0] == "bite: limit: 30s a run"


def test_a_red_proof_ends_with_the_load_at_its_start_and_end(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": "exit 0"}, bite("lint", "a planted word"))
    assert prove(root) == 1
    last = capsys.readouterr().out.splitlines()[-1]
    assert re.fullmatch(r"bite: load: \d+\.\d on \d+ cores at the start, .* at the end", last)


def test_a_green_proof_prints_no_load(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    assert prove(root) == 0
    assert "bite: load:" not in capsys.readouterr().out


def test_a_missing_load_average_is_unknown(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delattr(os, "getloadavg")
    root = project(tmp_path / "repo", {"lint": "exit 0"}, bite("lint", "a planted word"))
    assert prove(root) == 1
    assert "bite: load: unknown at the start, unknown at the end" in capsys.readouterr().out


def test_a_red_run_over_twice_the_fastest_green_run_says_how_much_slower(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    body = 'if grep -rl planted src; then sleep 1; echo "no words"; exit 1; fi'
    root = project(tmp_path / "repo", {"lint": body}, bite("lint", "a planted word"))
    assert prove(root) == 1
    line = capsys.readouterr().out.splitlines()[1]
    assert re.search(
        r"RED FOR ANOTHER REASON \(\d+\.\ds, lane 0; \d+\.\dx this gate's fastest green run\)", line
    )


def test_a_red_run_no_slower_than_its_green_runs_says_nothing_more(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": "exit 0"}, bite("lint", "a planted word"))
    assert prove(root) == 1
    assert "fastest green run" not in capsys.readouterr().out


SLEEPY = f"sleep 0.3; {LINT}"
WHOLE_AND_NARROWED = bite("lint", "whole") + bite("lint", "narrowed") + 'args = ["src"]\n'
CURE = (
    "a bite of a whole-tree gate is narrowed: its args name one file, one target or one mutant,"
    " or its `whole` says why it cannot be"
)


def recorded(root: Path) -> list[dict[str, object]]:
    lines = (root / gatelib.STATE / "timing.jsonl").read_text(encoding="utf-8").splitlines()
    return [record for record in map(json.loads, lines) if record.get("kind") == "fault"]


def lint_config_changed(root: Path) -> None:
    reads = with_reads("- lint: lint.cfg\n- format: lint.cfg\n")
    replaced(root, BINDING, "## Speed", f"{reads}\n## Speed")
    changed(root)
    write(root, "lint.cfg", "rules = fewer\n")
    commit(root, "feat(core): a rule changed")


@pytest.mark.parametrize(
    ("prepare", "flags"),
    [
        pytest.param(None, (), id="whole"),
        pytest.param(None, ("--gate", "lint"), id="one gate"),
        pytest.param(None, ("--pull-request-gates",), id="the pull request's gates"),
        pytest.param(lint_config_changed, ("--changed",), id="changed"),
        pytest.param(None, ("--jobs", "2"), id="two lanes"),
    ],
)
def test_the_proof_records_each_fault_with_its_gate_its_seconds_and_whether_it_passes_args(
    tmp_path: Path,
    *,
    monkeypatch: pytest.MonkeyPatch,
    prepare: Callable[[Path], None] | None,
    flags: tuple[str, ...],
) -> None:
    monkeypatch.setenv("RATCHET_RUN", "run-7")
    gates = {"lint": SLEEPY, "format": SLEEPY}
    registry = WHOLE_AND_NARROWED + bite("format", "whole")
    root = project(tmp_path / "repo", gates, registry)
    if prepare is not None:
        prepare(root)
    assert prove(root, *flags) == 0
    found = recorded(root)
    gates_proved = ["lint"] if "--gate" in flags else ["format", "lint"]
    assert sorted((r["gate"], r["bite"], r["narrowed"], r["verdict"]) for r in found) == sorted(
        [("lint", "whole", False, "bites"), ("lint", "narrowed", True, "bites")]
        + ([("format", "whole", False, "bites")] if "format" in gates_proved else [])
    )
    assert all(isinstance(r["seconds"], float) and r["seconds"] >= 0.6 for r in found)
    assert {r["run"] for r in found} == {"run-7"}
    assert all(r["at"] and r["tree"] for r in found)


def test_a_fault_over_the_tier0_ceiling_whose_bite_passes_no_args_is_named_with_the_cure(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": SLEEPY}, WHOLE_AND_NARROWED)
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    assert prove(root) == 0
    out = capsys.readouterr().out.splitlines()
    slow = [line for line in out if line.startswith("bite: slow: ")]
    assert len(slow) == 1, out
    pattern = r"bite: slow: lint: whole: \d+\.\ds with no args, over the tier0 ceiling of 0\.5s; "
    assert re.fullmatch(pattern + re.escape(CURE), slow[0]), slow[0]
    assert out.index(slow[0]) == len(out) - 2, "named after the verdicts, before the total"


@pytest.mark.parametrize(
    "thresholds",
    [
        pytest.param(None, id="no thresholds"),
        pytest.param(ceilings(tier1=0.1), id="no tier0 ceiling"),
        pytest.param(ceilings(tier0=60), id="under the ceiling"),
        pytest.param(ceilings(tier0=0), id="a ceiling of zero"),
        pytest.param(ceilings(tier0=-3), id="a ceiling below zero"),
        pytest.param("[ceilings.seconds\n", id="thresholds that do not parse"),
    ],
)
def test_no_fault_is_named_slow_without_a_tier0_ceiling_it_ran_over(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], thresholds: str | None
) -> None:
    root = project(tmp_path / "repo", {"lint": SLEEPY}, bite("lint", "whole"))
    if thresholds is not None:
        write(root, "quality/thresholds.toml", thresholds)
        commit(root, "thresholds")
    assert prove(root, "--limit", "60") == 0
    assert "bite: slow:" not in capsys.readouterr().out
    conformance.run(root)
    assert "slow:" not in capsys.readouterr().out


def test_thresholds_nested_too_deep_to_parse_name_nothing_slow(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "whole"))
    write(root, "quality/thresholds.toml", "a = " + "[" * 5000 + "]" * 5000 + "\n")
    timing = root / runrecord.TIMING
    timing.parent.mkdir()
    fault = {"kind": "fault", "gate": "lint", "bite": "whole", "seconds": 9.0, "narrowed": False}
    timing.write_text(json.dumps(fault) + "\n", encoding="utf-8")
    assert project_bite.recorded_slow(root) == []


def test_a_slow_fault_is_named_however_many_records_follow_it(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "whole"))
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    fault = {"kind": "fault", "gate": "lint", "bite": "whole", "seconds": 9.0, "narrowed": False}
    later = (json.dumps({**fault, "bite": "later", "seconds": 0.2}) + "\n").encode()
    timing = root / runrecord.TIMING
    timing.parent.mkdir()
    timing.write_bytes((json.dumps(fault) + "\n").encode() + later * (3 * 2**20 // len(later)))
    [line] = project_bite.recorded_slow(root)
    assert line.startswith(f"{REGISTRY}: lint: whole: 9.0s with no args"), line


def test_conformance_reads_the_record_once_for_all_it_takes_from_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(
        tmp_path / "repo",
        {"lint": LINT},
        bite("lint", "whole"),
        speed="- Local caches: `deps.lock`\n",
    )
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5, tier2=3000))
    fault = {"kind": "fault", "gate": "lint", "bite": "whole", "seconds": 9.0, "narrowed": False}
    records = [
        {"key": "bite-all", "seconds": 1234.0},
        {"kind": runrecord.TIER},
        {"kind": runrecord.CACHE_MISSING, "path": "deps.lock"},
        fault,
    ]
    timing = root / runrecord.TIMING
    timing.parent.mkdir()
    timing.write_text("".join(json.dumps(each) + "\n" for each in records), encoding="utf-8")
    read = runrecord.read
    opened: list[Path] = []

    def counted(path: Path) -> Iterator[dict[str, object]]:
        opened.append(path)
        return read(path)

    monkeypatch.setattr(runrecord, "read", counted)
    conformance.run(root)
    out = capsys.readouterr().out
    assert "the last full proof took 1234s" in out
    assert "the Local caches bullet names deps.lock, which did not exist after the last tier" in out
    assert f"slow: {REGISTRY}: lint: whole: 9.0s with no args" in out
    assert opened == [timing], "one pass over the record for the whole run"


def test_a_bite_left_whole_on_purpose_is_named_with_its_reason_by_the_proof_alone(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    reason = "the runner filters after its own selection, so a narrowed run hides an emptied folder"
    registry = bite("lint", "whole") + f'whole = "{reason}"\n'
    root = project(tmp_path / "repo", {"lint": SLEEPY}, registry)
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    assert prove(root) == 0
    slow = [line for line in capsys.readouterr().out.splitlines() if "slow:" in line]
    assert len(slow) == 1
    assert slow[0].endswith(f"over the tier0 ceiling of 0.5s; whole on purpose: {reason}")
    conformance.run(root)
    assert "slow:" not in capsys.readouterr().out


def test_conformance_names_a_slow_fault_from_the_last_proof_until_its_bite_is_narrowed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": SLEEPY}, WHOLE_AND_NARROWED)
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    conformance.run(root)
    assert "slow:" not in capsys.readouterr().out, "no record of a run is no finding"
    assert prove(root) == 0
    capsys.readouterr()
    assert conformance.run(root) == conformance.run(root)
    notes = [line for line in capsys.readouterr().out.splitlines() if line.startswith("slow:")]
    pattern = (
        r"slow: quality/bites\.toml: lint: whole: \d+\.\ds with no args, over the tier0 ceiling"
        r" of 0\.5s; "
    )
    assert len(notes) == 2, notes
    assert notes[0] == notes[1], "the same record gives the same note"
    assert re.fullmatch(pattern + re.escape(CURE), notes[0]), notes[0]
    narrowed = bite("lint", "whole") + 'args = ["src"]\n'
    write(root, REGISTRY, narrowed + bite("lint", "narrowed") + 'args = ["src"]\n')
    conformance.run(root)
    assert "slow:" not in capsys.readouterr().out, "a record of a bite since narrowed is stale"


def test_conformance_reads_only_the_last_whole_run_of_a_bite_that_still_passes_no_args(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": SLEEPY}, bite("lint", "whole"))
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    fault = {"kind": "fault", "gate": "lint", "bite": "whole", "narrowed": False}
    rows = [
        {**fault, "seconds": 9.0},
        {**fault, "seconds": 0.2},
        {**fault, "bite": "gone", "seconds": 9.0},
        {"key": "lint", "seconds": 9.0},
    ]
    timing = root / gatelib.STATE / "timing.jsonl"
    timing.parent.mkdir()
    timing.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
    conformance.run(root)
    assert "slow:" not in capsys.readouterr().out, "the last run of the bite was quick"
    for last in ({**fault, "seconds": 9.0, "narrowed": True}, {**fault, "seconds": "9"}):
        timing.write_text(json.dumps(last) + "\n", encoding="utf-8")
        conformance.run(root)
        assert "slow:" not in capsys.readouterr().out, last


@pytest.mark.parametrize(("each", "named"), [(0.25, False), (0.3, True)], ids=["at", "over"])
def test_a_fault_is_slow_only_when_it_took_more_than_the_tier0_ceiling(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    *,
    each: float,
    named: bool,
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "whole"))
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    run = project_bite.Shell.run

    def timed(*args: object, **kwargs: int) -> project_bite.Run:
        return run(*args, **kwargs)._replace(seconds=each)  # type: ignore[arg-type]

    monkeypatch.setattr(project_bite.Shell, "run", timed)
    assert prove(root) == 0
    assert [record["seconds"] for record in recorded(root)] == [each * 2]
    assert ("bite: slow: lint: whole:" in capsys.readouterr().out) is named
    conformance.run(root)
    assert ("slow: quality/bites.toml: lint: whole:" in capsys.readouterr().out) is named


@pytest.mark.parametrize("args", ["args = []\n", 'args = [" "]\n'])
def test_args_that_name_nothing_narrow_nothing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], args: str
) -> None:
    root = project(tmp_path / "repo", {"lint": SLEEPY}, bite("lint", "whole") + args)
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    assert prove(root) == 0
    assert [record["narrowed"] for record in recorded(root)] == [False]
    out = capsys.readouterr().out
    assert re.search(r"bite: slow: lint: whole: .*; " + re.escape(CURE), out), out
    conformance.run(root)
    assert "slow: quality/bites.toml: lint: whole:" in capsys.readouterr().out
    reason = "the runner filters after its own selection"
    write(root, REGISTRY, bite("lint", "whole") + args + f'whole = "{reason}"\n')
    assert project_bite.read_registry((root / REGISTRY).read_text())[1] == []
    conformance.run(root)
    assert "slow:" not in capsys.readouterr().out, "a reason beside args that narrow nothing"


@pytest.mark.parametrize(
    ("before", "after", "again"),
    [
        pytest.param("", 'whole = "a reason"\n', False, id="a reason added"),
        pytest.param('whole = "a reason"\n', 'whole = "another"\n', False, id="a reason edited"),
        pytest.param('args = ["src"]\n', 'whole = "a reason"\n', True, id="args to a reason"),
        pytest.param('whole = "a reason"\n', 'args = ["src"]\n', True, id="a reason to args"),
    ],
)
def test_a_change_to_whole_alone_proves_no_gate_again_and_a_swap_with_args_does(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], *, before: str, after: str, again: bool
) -> None:
    rest = bite("tests", WORD) + bite("slow", WORD)
    root = targeted(tmp_path, registry=bite("lint", WORD) + before + rest)
    write(root, REGISTRY, bite("lint", WORD) + after + rest)
    assert prove(root, "--changed") == 0
    assert (proved(shown(capsys).splitlines()) == ["lint"]) is again


def read_only_record(record: Path) -> None:
    record.parent.mkdir()
    record.write_text("", encoding="utf-8")
    record.chmod(0o444)


def read_only_folder(record: Path) -> None:
    record.parent.mkdir()
    record.parent.chmod(0o555)


def record_is_a_folder(record: Path) -> None:
    record.mkdir(parents=True)


def state_is_a_file(record: Path) -> None:
    record.parent.write_text("not a folder\n", encoding="utf-8")


def record_is_a_fifo(record: Path) -> None:
    record.parent.mkdir()
    os.mkfifo(record)


def record_is_linked_out(record: Path) -> None:
    outside = record.parents[2] / "outside.jsonl"
    outside.write_text("", encoding="utf-8")
    record.parent.mkdir()
    record.symlink_to(outside)


def state_is_linked_out(record: Path) -> None:
    outside = record.parents[2] / "outside"
    outside.mkdir()
    record.parent.symlink_to(outside)


def apart(script: str, *argv: str) -> subprocess.CompletedProcess[str]:
    command = [sys.executable, str(Path(project_bite.__file__).with_name(script)), *argv]
    return subprocess.run(  # noqa: S603 # -- this interpreter and the plugin's own script
        command, capture_output=True, text=True, timeout=60, check=False
    )


def settled(out: str) -> list[str]:
    lines = AID.sub("", TIMING.sub("", out)).splitlines()
    return [re.sub(r" in \d+s$", "", line) for line in lines]


@pytest.mark.skipif(os.geteuid() == 0, reason="root writes through a read-only file or folder")
@pytest.mark.parametrize(
    "unwritable",
    [
        read_only_record,
        read_only_folder,
        record_is_a_folder,
        state_is_a_file,
        record_is_a_fifo,
        record_is_linked_out,
        state_is_linked_out,
    ],
)
def test_a_proof_that_cannot_record_says_so_once_and_is_otherwise_the_same_run(
    tmp_path: Path, unwritable: Callable[[Path], None]
) -> None:
    registry = bite("lint", "one") + bite("lint", "two") + bite("format", "three")

    def made(name: str) -> Path:
        root = project(tmp_path / name, {"lint": LINT, "format": LINT}, registry)
        write(root, ".gitignore", "ignored/\n*.secret\n.ratchet\n")
        commit(root, "the state folder is ignored")
        return root

    recorded_run = apart("project_bite.py", "--root", str(made("records")), "--jobs", "1")
    root = made("repo")
    unwritable(root / runrecord.TIMING)
    run = apart("project_bite.py", "--root", str(root), "--jobs", "1")
    said = [line for line in run.stdout.splitlines() if line.startswith("bite: not recorded: ")]
    assert len(said) == 1, run.stdout
    assert said[0].startswith("bite: not recorded: .ratchet/timing.jsonl: "), said
    assert (run.returncode, recorded_run.returncode) == (0, 0), run.stdout + run.stderr
    assert settled(run.stdout.replace(said[0] + "\n", "")) == settled(recorded_run.stdout)
    outside = [*tmp_path.glob("outside.jsonl"), *tmp_path.glob("outside/*")]
    assert [path.read_text() for path in outside] in ([], [""]), "nothing written outside"


def test_conformance_on_a_record_that_is_a_fifo_finishes_as_with_no_record(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "whole"))
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    without = apart("conformance.py", str(root))
    record_is_a_fifo(root / runrecord.TIMING)
    run = apart("conformance.py", str(root))
    assert (run.returncode, run.stdout) == (without.returncode, without.stdout), run.stderr


@pytest.mark.parametrize(
    "line",
    [
        '{"kind": "fault", "gate": ["lint"], "bite": "whole", "seconds": 9.0, "narrowed": false}',
        '{"kind": "fault", "gate": "lint", "bite": {"a": 1}, "seconds": 9.0, "narrowed": false}',
        '{"kind":"fault","gate":"lint","bite":"whole","seconds":Infinity,"narrowed":false}',
        "[" * 100_000,
    ],
    ids=["a gate that is a list", "a bite that is a table", "seconds without end", "deep"],
)
def test_conformance_reads_past_a_record_it_cannot_use(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], line: str
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "whole"))
    write(root, "quality/thresholds.toml", ceilings(tier0=0.5))
    commit(root, "thresholds")
    code = conformance.run(root)
    without = capsys.readouterr().out
    timing = root / runrecord.TIMING
    timing.parent.mkdir()
    timing.write_text(line + "\n", encoding="utf-8")
    assert conformance.run(root) == code
    assert capsys.readouterr().out == without


def test_a_gate_that_times_out_only_with_the_fault_planted_is_timed_out(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    body = f"if grep -rl planted src; then sleep 5; fi; {LINT}"
    root = project(tmp_path / "repo", {"lint": body}, bite("lint", "a planted word"))
    assert prove(root, "--limit", "1") == 1
    assert "bite: lint: a planted word: TIMED OUT\n" in shown(capsys)


def test_a_later_run_that_times_out_turns_a_bite_into_timed_out_not_not_proven(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    counted = tmp_path / "runs"
    body = f'echo x >> {counted}; if [ "$(wc -l < {counted})" -ge 3 ]; then sleep 5; fi; {LINT}'
    root = project(tmp_path / "repo", {"lint": body}, bite("lint", "a planted word"))
    assert prove(root, "--limit", "1") == 1
    assert "bite: lint: a planted word: TIMED OUT\n" in shown(capsys)


def test_a_repository_with_no_commit_cannot_be_copied(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = tmp_path / "repo"
    git(tmp_path, "init", "-q", "-b", "main", str(root))
    write(root, "docs/process/binding.md", f"# Binding\n\n## Gates\n\n{TABLE}{row('lint')}")
    write(root, "quality/bites.toml", bite("lint", "a planted word"))
    assert prove(root) == 1
    out = shown(capsys)
    assert "git rev-parse HEAD failed" in out
    assert out.endswith("bite: red\n")


ROWS = (
    row("lint")
    + "| short | a tool |\n"
    + row("format", tool="none: nothing to format; ADR 0001")
    + row("markers", tool="`ratchet` plugin `scripts/markers.py`")
    + row("shipped", tool="`ratchet` plugin `scripts/bite.py` and `scripts/project_bite.py`")
    + row("pins", tool="uv and `ratchet` plugin `scripts/pins.py`")
    + row("unbound", tool="")
    + row("waiting", tool="later: code:listener")
    + "| no entry | a tool | 2 | | |\n"
)


def test_the_gates_table_is_read_row_by_row_and_a_tool_the_repository_chose_is_bound() -> None:
    rows = project_bite.gate_rows(f"# Binding\n\n## Gates\n\n{TABLE}{ROWS}\n## Speed\n\n| a |\n")
    assert [(r.gate, r.bound) for r in rows] == [
        ("lint", True),
        ("format", False),
        ("markers", False),
        ("shipped", False),
        ("pins", True),
        ("unbound", False),
        ("waiting", False),
        ("", True),
    ]
    assert rows[0] == project_bite.Row("lint", "a tool", "0", "sh gate lint")
    assert project_bite.gate_rows("# Binding\n\nNo table.\n") == []
    crlf = (
        "# Binding\r\n\r\n## Gates   \r\n\r\n"
        f"{TABLE.replace(chr(10), chr(13) + chr(10))}"
        "| unit | pytest | 1 | | `just test --all` |\r\n"
        "| bare | tool | 1 | | `just` |\r\n"
    )
    crlf_rows = project_bite.gate_rows(crlf)
    assert [(r.gate, r.command) for r in crlf_rows] == [
        ("test", "just test --all"),
        ("just", "just"),
    ]
    start_only = f"## Gates\n\n{TABLE}| unit | pytest | 1 | | `just check --fast` |\n"
    assert [r.gate for r in project_bite.gate_rows(start_only)] == ["check"]


@pytest.mark.parametrize(
    ("registry", "problem"),
    [
        ("[[bite]\n", "Expected"),
        ('speed = "fast"\n', "unknown key 'speed'"),
        ("bite = 3\n", "'bite' is written as [[bite]] tables"),
        ("bite = [3]\n", "'bite' is written as [[bite]] tables"),
        ("setup = [3]\n", "'setup' is a list of non-empty strings"),
        ('setup = "make"\n', "'setup' is a list of non-empty strings"),
        ('include = ["../outside"]\n', "'include' names paths inside the repository"),
        (bite("lint", "x") + "tier = 0\n", "bite 1 (lint): unknown key 'tier'"),
        (bite("lint", "x") + 'commit = "yes"\n', "bite 1 (lint): 'commit' is true or false"),
        (bite("lint", "x") + 'stage = "yes"\n', "bite 1 (lint): 'stage' is true or false"),
        (bite("lint", "x") + "stage = 1\n", "bite 1 (lint): 'stage' is true or false"),
        (
            bite("lint", "x") + "stage = true\ncommit = true\n",
            "bite 1 (lint): a bite sets 'stage' or 'commit', not both",
        ),
        (bite("lint", "x") + 'args = "5"\n', "bite 1 (lint): 'args' is a list of non-empty"),
        (bite("lint", "x") + 'whole = ""\n', "bite 1 (lint): 'whole' is a non-empty string"),
        (
            bite("lint", "x") + 'args = ["a"]\nwhole = "it cannot be narrowed"\n',
            "bite 1 (lint): a bite narrows its gate with 'args' or says in 'whole' why it cannot",
        ),
        (bite("lint", ""), "bite 1 (lint): 'name' is a non-empty string"),
        (bite("lint", "x", expect=" "), "bite 1 (lint): 'expect' is a non-empty string"),
        (f'[[bite]]\nname = "x"\n{PLANT}\nexpect = "y"\n', "bite 1 (?): 'gate' is a non-empty"),
        (bite("lint", "x", ""), "bite 1 (lint): a bite plants exactly one fault"),
        (bite("lint", "x", f'{PLANT}\nremove = ["a"]'), "bite 1 (lint): a bite plants exactly one"),
        (bite("lint", "x", "remove = []"), "bite 1 (lint): 'remove' names no glob"),
        (bite("lint", "x", 'remove = "tests"'), "bite 1 (lint): 'remove' is a list of non-empty"),
        (bite("lint", "x", 'patch = "fault.patch"'), "'patch' is a path under quality/bites/"),
        (bite("lint", "x", 'patch = "quality/bites/../../x"'), "'patch' is a path under quality/"),
        (bite("lint", "x", "patch = 3"), "bite 1 (lint): 'patch' is a non-empty string"),
        (bite("lint", "x", 'write = "src/a.txt"'), "'write' is { path = ..., content = ... }"),
        (bite("lint", "x", 'write = { path = "a" }'), "'write' is { path = ..., content = ... }"),
        (
            bite("lint", "x", 'write = { path = "/etc/passwd", content = "x" }'),
            "'write' names a path inside the repository",
        ),
        (
            bite("lint", "x", 'write = { path = "a", content = [1] }'),
            "'content' is a list of non-empty strings",
        ),
        (bite("lint", "x", 'write = { path = "", content = "x" }'), "'path' is a non-empty string"),
        (bite("lint", "x", 'replace = "a.txt"'), "'replace' is { path = ..., old = ..., new = ."),
        (bite("lint", "x", 'replace = [{ path = "a" }]'), "'replace' is { path = ..., old = ."),
        (bite("lint", "x", "replace = []"), "bite 1 (lint): 'replace' names no text"),
        (
            bite("lint", "x", 'replace = { path = "../a", old = "b", new = "c" }'),
            "'replace' names a path inside the repository",
        ),
        (
            bite("lint", "x", 'replace = { path = "a", old = "", new = "c" }'),
            "'old' is a non-empty string",
        ),
        (bite("lint", "x", 'replace = { path = "a", old = "b", new = 3 }'), "'new' is a string"),
    ],
)
def test_a_registry_that_is_malformed_says_where(registry: str, problem: str) -> None:
    _, problems = project_bite.read_registry(registry)
    assert len(problems) == 1
    assert problem in problems[0]


def test_a_well_formed_bite_is_read_whole_and_a_malformed_one_is_left_out() -> None:
    source = (
        'setup = ["make deps"]\n'
        + bite("lint", "x", 'write = { path = "a.txt", content = ["-----BEGIN ", "KEY-----\\n"] }')
        + 'args = ["5"]\ncommit = true\n'
        + bite("lint", "y", "patch = 3")
        + bite("perf", "z", 'remove = ["bench/**"]')
    )
    registry, problems = project_bite.read_registry(source)
    assert registry.setup == ("make deps",)
    assert registry.bites == (
        project_bite.Bite(
            "lint",
            "x",
            "L001",
            project_bite.Write("a.txt", "-----BEGIN KEY-----\n"),
            args=("5",),
            commit=True,
        ),
        project_bite.Bite("perf", "z", "L001", project_bite.Remove(("bench/**",))),
    )
    (claimed,) = project_bite.read_registry(bite("lint", "x", PLANT + '\nproof = "a-proof"'))[
        0
    ].bites
    assert claimed.proof == "a-proof"
    (staged_bite,) = project_bite.read_registry(bite("lint", "x", PLANT + "\nstage = true"))[
        0
    ].bites
    assert staged_bite.stage is True
    assert staged_bite.commit is False
    assert problems == ["bite 2 (lint): 'patch' is a non-empty string"]
    kept, problems = project_bite.read_registry("setup = [3]\n" + bite("lint", "x"))
    assert [b.name for b in kept.bites] == ["x"]
    assert problems == ["'setup' is a list of non-empty strings"]


def test_conformance_hears_of_every_gap_in_the_registry(tmp_path: Path) -> None:
    rows = (
        row("lint")
        + row("unit, property and fitness tests").replace("`sh gate unit", "`sh gate tests")
        + row("performance budget").replace("`sh gate performance budget`", "`sh gate perf`")
        + row("format", tool="none: nothing to format; ADR 0001")
    )
    rows = rows.replace("`sh gate tests, property and fitness tests`", "`sh gate tests`")
    registry = (
        bite("lint", "x")
        + bite("lint", "x")
        + bite("lnit", "y")
        + bite("lint", "z", 'patch = "quality/bites/none.patch"')
        + bite("tests", "a failing test")
        + bite("perf", "slow")
        + bite("perf", "no benchmark", 'remove = ["bench/**"]')
    )
    root = project(tmp_path / "repo", {}, registry, rows=rows)
    assert project_bite.failures(root) == [
        "quality/bites.toml: gate 'lint' has two bites named 'x'",
        "quality/bites.toml: bite 'y' names gate 'lnit', which is no row's entry point",
        "quality/bites.toml: bite 'z' applies quality/bites/none.patch, which is missing",
        (
            "quality/bites.toml: gate 'tests' (unit, property and fitness tests) judges a "
            "collection and no [[bite]] uses 'remove' to show it red when the collection is empty"
        ),
        (
            "quality/bites.toml: bite 'no benchmark' of gate 'perf' cannot be planted: no file git"
            " sees matches bench/**; write the globs to match the collection as it is now"
        ),
    ]
    (root / "quality/bites.toml").unlink()
    absent = project_bite.failures(root)
    assert absent[0] == "quality/bites.toml: missing; every gate bound to a tool needs a [[bite]]"
    assert absent[1:] == [
        f"quality/bites.toml: gate '{gate}' ({question}) is bound to a tool and no [[bite]]"
        " plants a fault for it"
        for gate, question in (
            ("lint", "lint"),
            ("tests", "unit, property and fitness tests"),
            ("perf", "performance budget"),
        )
    ]
    (root / "docs/process/binding.md").unlink()
    assert project_bite.failures(root) == [
        "quality/bites.toml: missing; every gate bound to a tool needs a [[bite]]"
    ]


def test_a_question_that_requires_a_proof_is_unproven_until_a_bite_claims_it(
    tmp_path: Path,
) -> None:
    rows = (
        row("telemetry emitted", "1").replace("`sh gate telemetry emitted`", "`sh gate telemetry`")
        + row("load smoke", "1", tool="none: nothing to boot; ADR 0001")
        + row("changed flags off and on", "1").replace(
            "gate changed flags off and on", "gate flags"
        )
    )
    registry = (
        bite("telemetry", "a failing test")
        + bite("telemetry", "no test", 'remove = ["tests/**"]')
        + bite("flags", "a broken state", PLANT + '\nproof = "broken-flag-state"')
    )
    root = project(tmp_path / "repo", {}, registry, rows=rows)
    assert project_bite.failures(root) == [
        (
            "quality/bites.toml: gate 'telemetry' (telemetry emitted) has no [[bite]] with proof ="
            ' "outside-the-seam": an entry point registered outside the instrumented seam, which'
            " emits nothing"
        )
    ]
    claimed = bite("telemetry", "past the seam", PLANT + '\nproof = "outside-the-seam"')
    write(root, "quality/bites.toml", registry + claimed)
    assert project_bite.failures(root) == []
    write(root, "quality/bites.toml", registry + claimed.replace('"outside-the-seam"', "3"))
    assert project_bite.failures(root)[0] == (
        "quality/bites.toml: bite 4 (telemetry): 'proof' is a non-empty string"
    )


def test_the_scripts_own_environment_names_no_other_tree(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GIT_DIR", "/somewhere/.git")
    assert "GIT_DIR" not in project_bite.environment()
    assert project_bite.environment()["PATH"] == os.environ["PATH"]


def test_a_run_around_the_copy_hands_its_run_id_to_no_gate_in_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("RATCHET_RUN", "the-tiers-run")
    assert "RATCHET_RUN" not in project_bite.environment()


def test_a_sharded_bite_hands_no_shard_variables_to_an_inner_gate(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SHARD", "3")
    monkeypatch.setenv("SHARDS", "3")
    env = project_bite.environment()
    assert "SHARD" not in env
    assert "SHARDS" not in env


@pytest.mark.parametrize("path", ["link/planted.txt", "file-link"])
def test_a_write_fault_does_not_follow_a_tracked_link_out_of_the_copy(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], path: str
) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "kept.txt").write_text("the owner's\n", encoding="utf-8")
    fault = f'write = {{ path = "{path}", content = "planted\\n" }}'
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "through a link", fault))
    (root / "link").symlink_to(outside, target_is_directory=True)
    (root / "file-link").symlink_to(outside / "kept.txt")
    commit(root, "feat(core): two links out of the repository")
    assert prove(root) == 1
    assert f"{path} is reached through a symbolic link" in shown(capsys)
    assert sorted(p.name for p in outside.iterdir()) == ["kept.txt"]
    assert (outside / "kept.txt").read_text(encoding="utf-8") == "the owner's\n"


def test_a_write_fault_through_a_link_that_stays_in_the_copy_is_not_planted_either(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    fault = 'write = { path = "alias.txt", content = "planted\\n" }'
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "through a link", fault))
    (root / "alias.txt").symlink_to("src/code.txt")
    commit(root, "feat(core): a link inside the repository")
    before = state(root)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: through a link: THE FAULT WAS NOT PLANTED\n  alias.txt is reached" in out
    assert state(root) == before


@pytest.mark.parametrize("include", ["ignored/out", "ignored/out/kept.txt", "env.secret"])
def test_an_include_that_leaves_the_repository_through_a_link_is_red(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], include: str
) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "kept.txt").write_text("not the repository's\n", encoding="utf-8")
    registry = f'include = ["{include}"]\n' + bite("lint", "a planted word")
    root = project(tmp_path / "repo", {"lint": LINT}, registry)
    (root / "ignored").mkdir()
    (root / "ignored/out").symlink_to(outside, target_is_directory=True)
    (root / "env.secret").symlink_to(outside / "kept.txt")
    assert prove(root) == 1
    out = shown(capsys)
    assert f"include '{include}' leaves the repository through a symbolic link" in out
    assert "bites" not in out


READS_IGNORED = 'if grep -l planted x.secret 2>/dev/null; then echo "L001 planted"; exit 1; fi'
BLIND = 'write = { path = "docs/n.txt", content = "nothing the gate reads\\n" }'


def links_to_a_secret(root: Path) -> None:
    (root / "ign-link").symlink_to("x.secret")
    commit(root, "feat(core): a tracked link to a file git ignores")


def ignores_in_a_nested_gitignore(root: Path) -> None:
    write(root, "docs/.gitignore", "local.txt\n")
    commit(root, "chore(core): a nested ignore rule")


def ignores_in_the_exclude_file(root: Path) -> None:
    with (root / ".git/info/exclude").open("a", encoding="utf-8") as exclude:
        exclude.write("local.txt\n")


def adds_a_submodule(root: Path) -> None:
    head = git(root, "rev-parse", "HEAD")
    git(root, "update-index", "--add", "--cacheinfo", f"160000,{head},sub")
    git(root, "commit", "-q", "-m", "feat(core): a submodule")


def links_to_a_directory(root: Path) -> None:
    (root / "dirlink").symlink_to("src", target_is_directory=True)
    commit(root, "feat(core): a tracked link to a directory")


def links_to_a_tracked_file(root: Path) -> None:
    (root / "alias.txt").symlink_to("src/code.txt")
    commit(root, "feat(core): a tracked link to a tracked file")


@pytest.mark.parametrize(
    "case",
    [
        (
            'write = { path = "ign-link", content = "planted\\n" }',
            links_to_a_secret,
            "ign-link is reached through a symbolic link",
        ),
        (
            'replace = { path = "ign-link", old = "x", new = "y" }',
            links_to_a_secret,
            "ign-link is reached through a symbolic link",
        ),
        (
            'write = { path = "src/.gitignore", content = "*\\nplanted\\n" }',
            None,
            "src/.gitignore would be a new .gitignore",
        ),
        (
            'write = { path = "docs/local.txt", content = "planted\\n" }',
            ignores_in_a_nested_gitignore,
            "docs/local.txt is ignored by git",
        ),
        (
            'write = { path = "local.txt", content = "planted\\n" }',
            ignores_in_the_exclude_file,
            "local.txt is ignored by git",
        ),
        (
            'write = { path = ".git/info/exclude", content = "*\\n" }',
            None,
            ".git/info/exclude is not a path in the work tree",
        ),
        (
            'write = { path = "sub/x.txt", content = "planted\\n" }',
            adds_a_submodule,
            "sub/x.txt is inside sub, a repository of its own",
        ),
        (
            'write = { path = "src/.gitattributes", content = "* text eol=crlf\\n" }',
            None,
            "src/.gitattributes would be a new .gitattributes",
        ),
        (
            'patch = "quality/bites/new-attributes.patch"',
            None,
            ".gitattributes would be a new .gitattributes",
        ),
        (
            'write = { path = "dirlink/code.txt", content = "planted\\n" }',
            links_to_a_directory,
            "dirlink/code.txt is reached through a symbolic link",
        ),
        ('remove = ["alias.txt"]', links_to_a_tracked_file, "alias.txt is reached through a"),
        ('patch = "quality/bites/new-secret.patch"', None, "x.secret is ignored by git"),
        ('patch = "quality/bites/edit-secret.patch"', None, "env.secret: does not exist in index"),
        (
            'patch = "quality/bites/rename-secret.patch"',
            None,
            "env.secret: does not exist in index",
        ),
    ],
)
def test_a_fault_is_planted_only_in_a_file_git_sees_and_never_through_a_link(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, Callable[[Path], None] | None, str],
) -> None:
    fault, prepare, says = case
    patches = {
        "new-secret": "--- /dev/null\n+++ b/x.secret\n@@ -0,0 +1 @@\n+planted\n",
        "edit-secret": "--- a/env.secret\n+++ b/env.secret\n@@ -1 +1 @@\n-clean\n+planted\n",
        "rename-secret": "diff --git a/env.secret b/x.txt\nsimilarity index 50%\n"
        "rename from env.secret\nrename to x.txt\n--- a/env.secret\n+++ b/x.txt\n"
        "@@ -1 +1 @@\n-clean\n+planted\n",
        "new-attributes": "--- /dev/null\n+++ b/.gitattributes\n@@ -0,0 +1 @@\n+* text eol=crlf\n"
        "--- a/src/code.txt\n+++ b/src/code.txt\n@@ -1 +1 @@\n-clean\n+planted\n",
    }
    for name, text in patches.items():
        write(tmp_path / "repo", f"quality/bites/{name}.patch", text)
    gate = f"{READS_IGNORED}\ngrep -rl planted src env.secret && {{ echo L001; exit 1; }}; exit 0"
    registry = (
        'include = ["env.secret"]\n' + bite("lint", "first", fault) + bite("lint", "blind", BLIND)
    )
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    write(root, "env.secret", "clean\n")
    if prepare is not None:
        prepare(root)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: first: THE FAULT WAS NOT PLANTED\n" in out
    assert says in out
    assert "bite: lint: blind: DOES NOT BITE" in out


def test_a_fault_in_a_file_another_name_shares_stays_in_the_name_it_was_planted_in(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = "grep -l planted x.secret && { echo L001; exit 1; }; exit 0"
    registry = (
        'setup = ["ln -f src/code.txt x.secret"]\n'
        + bite(
            "lint",
            "by replace",
            'replace = { path = "src/code.txt", old = "clean", new = "planted" }',
        )
        + bite("lint", "by write", 'write = { path = "src/code.txt", content = "planted\\n" }')
    )
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: by replace: DOES NOT BITE" in out
    assert "bite: lint: by write: DOES NOT BITE" in out


RETURNS = (
    "  the gate did not return to green once the fault was gone, so its red may come from what"
    " its own runs leave and not from the fault"
)


def test_each_bite_is_judged_against_a_green_run_of_its_own_just_before_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = (
        "test -f ignored/seen && { echo L001 still red; exit 1; }\n"
        "grep -rl planted src && { mkdir -p ignored; touch ignored/seen; echo L001; exit 1; }\n"
        "exit 0"
    )
    registry = bite("lint", "first") + bite("lint", "blind", BLIND)
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert f"bite: lint: first: NOT PROVEN\n{RETURNS}\n  L001 still red" in out
    assert "bite: lint: blind: RED BEFORE THE FAULT\n  L001 still red" in out


@pytest.mark.parametrize("keeps", ["in a directory git ignores", "outside the copy"])
def test_a_gate_red_again_with_no_fault_planted_proves_no_bite_before_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], keeps: str
) -> None:
    count = "ignored/runs" if keeps == "in a directory git ignores" else str(tmp_path / "runs")
    gate = (
        f"mkdir -p ignored; n=$(cat {count} 2>/dev/null || echo 0); echo $((n + 1)) > {count}\n"
        'test "$n" -ge 1 && { echo "L001 on run $((n + 1))"; exit 1; }; exit 0'
    )
    root = project(tmp_path / "repo", {"lint": gate}, bite("lint", "blind", BLIND))
    assert prove(root) == 1
    out = shown(capsys)
    assert f"bite: lint: blind: NOT PROVEN\n{RETURNS}\n  L001 on run 3\n" in out
    assert "bite: red: 0 of 1 faults bit" in out


@pytest.mark.parametrize(
    "case",
    [
        ('replace = { path = "src/code.txt", old = "clean", new = "x" }', "  src/code.txt is not"),
        ('write = { path = "src/other.txt/x", content = "x" }', "Not a directory: 'src/other.txt'"),
        ('remove = ["src/code.txt"]', "  no file matches src/code.txt"),
        ('patch = "quality/bites/p.patch"', "  git apply"),
    ],
)
def test_every_kind_of_fault_that_cannot_be_planted_says_so_and_nothing_else(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], case: tuple[str, str]
) -> None:
    fault, says = case
    patch = "--- a/src/code.txt\n+++ b/src/code.txt\n@@ -1 +1 @@\n-clean\n+planted\n"
    write(tmp_path / "repo", "quality/bites/p.patch", patch)
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "gone", fault))
    (root / "src/code.txt").unlink()
    write(root, "src/other.txt", "clean\n")
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: gone: THE FAULT WAS NOT PLANTED\n" in out
    assert says in out


def test_a_file_a_gate_hid_from_git_is_gone_before_the_next_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = (
        "test -e new/x && { echo L001 left behind; exit 1; }\n"
        "mkdir -p new; echo x > new/.gitignore; echo planted > new/x\n"
        f"{LINT}"
    )
    registry = bite("lint", "first") + bite("lint", "second")
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_a_copy_that_cannot_be_put_back_as_it_stood_makes_the_run_red(
    tmp_path: Path, scratch: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = f"mkdir -p locked; echo planted > locked/f; chmod 555 locked\n{LINT}"
    root = project(tmp_path / "repo", {"lint": gate}, bite("lint", "first"))
    try:
        assert prove(root) == 1
    finally:
        for locked in scratch.rglob("locked"):
            locked.chmod(0o755)
    out = shown(capsys)
    assert "failed to remove locked" in out
    assert "bites" not in out


CACHING = (
    'h=$(cat src/* | cksum | cut -d" " -f1); mkdir -p ignored\n'
    "test -f ignored/$h && { cat ignored/$h; test ! -s ignored/$h; exit; }\n"
    "if grep -rl planted src; then echo L001 > ignored/$h; echo L001; exit 1; fi\n"
    ": > ignored/$h"
)
CANCELS = (
    'replace = [{ path = "src/code.txt", old = "clean", new = "planted" },'
    ' { path = "src/code.txt", old = "planted", new = "clean" }]'
)


@pytest.mark.parametrize(
    "case",
    [
        (
            CACHING,
            bite("lint", "first") + bite("lint", "blind", BLIND),
            ["first: bites", "blind: DOES NOT BITE"],
        ),
        (LINT, bite("lint", "cancels", CANCELS), ["cancels: DOES NOT BITE"]),
    ],
)
def test_a_cache_or_faults_that_cancel_get_the_verdict_the_gate_earns(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], case: tuple[str, str, list[str]]
) -> None:
    gate, registry, verdicts = case
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 1
    out = shown(capsys)
    for verdict in verdicts:
        assert f"bite: lint: {verdict}" in out


def tracks_an_ignored_file(root: Path) -> None:
    write(root, "kept.secret", "clean\n")
    git(root, "add", "--force", "kept.secret")
    commit(root, "chore(core): a file the index tracks and an ignore rule matches")


def skips_a_present_file(root: Path) -> None:
    write(root, "src/skipped.txt", "clean\n")
    commit(root, "feat(core): a file the index will skip")
    git(root, "update-index", "--skip-worktree", "src/skipped.txt")


def skips_an_absent_file(root: Path) -> None:
    skips_a_present_file(root)
    (root / "src/skipped.txt").unlink()


def deletes_a_tracked_ignored_file(root: Path) -> None:
    tracks_an_ignored_file(root)
    (root / "kept.secret").unlink()


@pytest.mark.parametrize(
    "case",
    [
        (
            'setup = ["mkdir -p reports"]\n',
            'test -d reports || { echo "L001 no reports/"; exit 1; }',
            None,
            "RED BEFORE THE FAULT",
        ),
        (
            "",
            'grep -q ran kept.secret && { echo "L001 stale"; exit 1; }; echo ran > kept.secret',
            tracks_an_ignored_file,
            "DOES NOT BITE",
        ),
    ],
    ids=["an empty directory setup made", "a tracked file an ignore rule matches"],
)
def test_the_first_green_run_judges_the_copy_as_every_later_run_does(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, str, Callable[[Path], None] | None, str],
) -> None:
    setup, gate, prepare, verdict = case
    root = project(
        tmp_path / "repo", {"lint": f"{gate}\nexit 0"}, setup + bite("lint", "blind", BLIND)
    )
    if prepare is not None:
        prepare(root)
    assert prove(root) == 1
    assert f"bite: lint: blind: {verdict}\n" in shown(capsys)


@pytest.mark.parametrize(
    "case",
    [
        (
            'replace = { path = "kept.secret", old = "clean", new = "planted" }',
            "grep -l planted kept.secret && { echo L001; exit 1; }",
            tracks_an_ignored_file,
            "bites",
        ),
        (
            'remove = ["kept.secret"]',
            'test -f kept.secret || { echo "L001 gone"; exit 1; }',
            tracks_an_ignored_file,
            "bites",
        ),
        (
            PLANT,
            'grep -rl planted src && { echo "*" >> .git/info/exclude; echo L001; exit 1; }',
            None,
            "bites",
        ),
        (
            'replace = { path = "src/skipped.txt", old = "clean", new = "planted" }',
            LINT,
            skips_a_present_file,
            "bites",
        ),
        (
            'write = { path = "src/skipped.txt", content = "planted\\n" }',
            LINT,
            skips_an_absent_file,
            "THE FAULT WAS NOT PLANTED",
        ),
        (
            'write = { path = "kept.secret", content = "planted\\n" }',
            "grep -l planted kept.secret && { echo L001; exit 1; }",
            deletes_a_tracked_ignored_file,
            "THE FAULT WAS NOT PLANTED",
        ),
    ],
    ids=[
        "a replace in a tracked file an ignore rule matches",
        "a remove of it",
        "a gate that writes the exclude file",
        "a file the index skips",
        "a file the index skips and the tree lacks",
        "a tracked file an ignore rule matches, deleted from the tree",
    ],
)
def test_what_a_fault_or_its_run_changed_is_put_back_before_the_next_bite(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    case: tuple[str, str, Callable[[Path], None] | None, str],
) -> None:
    fault, gate, prepare, verdict = case
    registry = bite("lint", "first", fault) + bite("lint", "blind", BLIND)
    root = project(tmp_path / "repo", {"lint": f"{gate}\nexit 0"}, registry)
    if prepare is not None:
        prepare(root)
    assert prove(root) == 1
    out = shown(capsys)
    assert f"bite: lint: first: {verdict}\n" in out
    assert "bite: lint: blind: DOES NOT BITE\n" in out


def test_a_fault_inside_a_repository_setup_made_is_not_planted(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    nest = (
        "git init -q vendor/x && echo a > vendor/x/a && git -C vendor/x add a\n"
        "git -C vendor/x -c user.name=a -c user.email=a@example.invalid commit -qm a\n"
    )
    write(tmp_path / "repo", "nest.sh", nest)
    gate = "grep -rl planted vendor && { echo L001; exit 1; }; exit 0"
    fault = 'write = { path = "vendor/x/planted.txt", content = "planted\\n" }'
    registry = (
        'setup = ["sh nest.sh"]\n' + bite("lint", "first", fault) + bite("lint", "blind", BLIND)
    )
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: first: THE FAULT WAS NOT PLANTED\n" in out
    assert "vendor/x/planted.txt is inside vendor/x, a repository of its own" in out
    assert "bite: lint: blind: DOES NOT BITE\n" in out


def fingerprint(root: Path) -> list[tuple[str, int, bytes]]:
    entries = []
    for path in sorted(root.rglob("*")):
        if ".git" in path.relative_to(root).parts or the_record(root, path):
            continue
        mode = path.lstat().st_mode
        held = (
            path.readlink().as_posix().encode()
            if path.is_symlink()
            else path.read_bytes()
            if path.is_file()
            else b""
        )
        entries.append((str(path.relative_to(root)), mode, held))
    return entries


INNER = "src/deep/inner.txt"
SWAPPED = {
    "write": 'write = { path = "src/deep/planted.txt", content = "planted\\n" }',
    "overwrite": f'write = {{ path = "{INNER}", content = "planted\\n" }}',
    "replace": f'replace = {{ path = "{INNER}", old = "clean", new = "planted" }}',
    "remove": f'remove = ["{INNER}"]',
    "patch": 'patch = "quality/bites/inner.patch"',
}


@pytest.mark.parametrize(
    "case",
    [(kind, at) for kind in sorted(SWAPPED) for at in ("src", "src/deep")]
    + [(kind, INNER) for kind in sorted(SWAPPED) if kind != "write"],
)
def test_a_path_swapped_for_a_link_between_the_check_and_the_plant_is_refused(
    tmp_path: Path,
    *,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    case: tuple[str, str],
) -> None:
    kind, swapped = case
    patch = "--- a/src/deep/inner.txt\n+++ b/src/deep/inner.txt\n@@ -1 +1 @@\n-clean\n+planted\n"
    write(tmp_path / "repo", "quality/bites/inner.patch", patch)
    write(tmp_path / "repo", "src/deep/inner.txt", "clean\n")
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "swapped", SWAPPED[kind]))
    before = fingerprint(root)
    checked = project_bite.owned

    def check_then_swap(copy: Path, *paths: str) -> object:
        verdict = checked(copy, *paths)
        (copy / swapped).rename(copy / "aside")
        (copy / swapped).symlink_to(root / swapped)
        return verdict

    monkeypatch.setattr(project_bite, "owned", check_then_swap)
    prove(root)
    assert fingerprint(root) == before
    out = shown(capsys)
    assert "bite: lint: swapped: THE FAULT WAS NOT PLANTED\n" in out
    assert "is reached through a symbolic link; a fault changes the copy's own file" in out


@pytest.mark.parametrize(
    "case", [(kind, at) for kind in ("write", "overwrite", "remove") for at in ("src", "src/deep")]
)
def test_a_directory_swapped_once_the_walk_holds_it_still_takes_the_fault(
    tmp_path: Path,
    *,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    case: tuple[str, str],
) -> None:
    kind, swapped = case
    write(tmp_path / "repo", INNER, "clean\n")
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "swapped", SWAPPED[kind]))
    before = fingerprint(root)
    copies: list[Path] = []
    checked, looked = project_bite.owned, project_bite.entry

    def record(copy: Path, *paths: str) -> None:
        copies.append(copy)
        checked(copy, *paths)

    def look_then_swap(here: int, name: str) -> os.stat_result | None:
        found = looked(here, name)
        if name in {"planted.txt", "inner.txt"} and not (copies[0] / "aside").exists():
            (copies[0] / swapped).rename(copies[0] / "aside")
            (copies[0] / swapped).symlink_to(root / swapped)
        return found

    monkeypatch.setattr(project_bite, "owned", record)
    monkeypatch.setattr(project_bite, "entry", look_then_swap)
    prove(root)
    assert fingerprint(root) == before
    assert "bite: lint: swapped: " in shown(capsys)


@pytest.mark.parametrize(
    "link",
    [
        "ln -s {root}/src src",
        "ln -s ../../../../../../../../../../../../../../.. src",
        "ln -s hop src && ln -s {root}/src hop",
    ],
    ids=["absolute", "relative", "chain"],
)
def test_a_setup_that_leaves_a_link_leading_out_of_the_copy_is_unsafe_and_red(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], link: str
) -> None:
    root = project(tmp_path / "repo", {"lint": "exit 0"}, "")
    setup = f"mv src aside && {link.format(root=root)}"
    (root / "quality/bites.toml").write_text(
        f"setup = [{json.dumps('sh -c ' + shlex.quote(setup))}]\n" + bite("lint", "f"),
        encoding="utf-8",
    )
    commit(root, "registry")
    before = fingerprint(root)
    assert prove(root) == 1
    assert fingerprint(root) == before
    out = shown(capsys)
    assert "setup left " in out
    assert "leads outside the scratch copy" in out


@pytest.mark.parametrize(
    "link",
    [
        "ln -s src alias",
        "ln -s ./src//. alias",
        "ln -s src/../src alias",
        'ln -s "$PWD/src" alias',
        'ln -s "$PWD" alias',
    ],
    ids=["relative", "dotted", "back up", "absolute", "the copy itself"],
)
def test_a_setup_link_that_stays_inside_the_copy_is_accepted_and_the_proof_goes_green(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], link: str
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, "")
    (root / "quality/bites.toml").write_text(
        f"setup = [{json.dumps('sh -c ' + shlex.quote(link))}]\n" + bite("lint", "a planted word"),
        encoding="utf-8",
    )
    commit(root, "registry")
    assert prove(root) == 0
    out = shown(capsys)
    assert "leads outside the scratch copy" not in out
    assert "bite: green" in out


def test_a_link_the_snapshot_holds_is_judged_though_the_directory_is_back_by_the_time_it_looks(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(tmp_path / "repo", {"lint": "exit 0"}, "")
    setup = f"mv src aside && ln -s {root / 'src'} src"
    (root / "quality/bites.toml").write_text(
        f"setup = [{json.dumps('sh -c ' + shlex.quote(setup))}]\n" + bite("lint", "f"),
        encoding="utf-8",
    )
    commit(root, "registry")
    before = fingerprint(root)
    looked = project_bite.contained

    def put_back_then_look(copy: Path, head: str) -> None:
        if (copy / "src").is_symlink():
            (copy / "src").unlink()
            (copy / "aside").rename(copy / "src")
        looked(copy, head)

    monkeypatch.setattr(project_bite, "contained", put_back_then_look)
    assert prove(root) == 1
    assert fingerprint(root) == before
    assert "leads outside the scratch copy" in shown(capsys)


@pytest.mark.parametrize("committed", [True, False], ids=["committed", "ignored"])
def test_a_link_reached_back_up_through_another_link_is_judged_by_where_the_first_leads(
    tmp_path: Path, *, capsys: pytest.CaptureFixture[str], committed: bool
) -> None:
    outside = tmp_path / "outside" / "sub"
    outside.mkdir(parents=True)
    root = project(tmp_path / "repo", {"lint": "exit 0"}, "")
    setup = 'ln -s "$PWD/L/../x" M'
    if committed:
        (root / "L").symlink_to(outside)
    else:
        setup = f'ln -s "{outside}" L && {setup}'
        (root / ".gitignore").write_text("ignored/\n*.secret\nL\n", encoding="utf-8")
    (root / "quality/bites.toml").write_text(
        f"setup = [{json.dumps('sh -c ' + shlex.quote(setup))}]\n" + bite("lint", "f"),
        encoding="utf-8",
    )
    commit(root, "registry")
    before = fingerprint(root)
    assert prove(root) == 1
    assert fingerprint(root) == before
    assert "setup left M" in shown(capsys)


def test_links_that_lead_round_in_a_ring_are_refused_as_leading_nowhere_safe(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": "exit 0"}, "")
    (root / "quality/bites.toml").write_text(
        f"setup = [{json.dumps('sh -c ' + shlex.quote('ln -s b a && ln -s a b'))}]\n"
        + bite("lint", "f"),
        encoding="utf-8",
    )
    commit(root, "registry")
    assert prove(root) == 1
    assert "leads outside the scratch copy" in shown(capsys)


def made_copy(tmp_path: Path) -> tuple[Path, project_bite.Copy]:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    (root / "src/junk.txt").write_text("real\n", encoding="utf-8")
    return root, copy


def test_a_directory_swapped_for_a_link_between_listing_and_restoring_never_reaches_the_real_tree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, copy = made_copy(tmp_path)
    (copy.path / "src/junk.txt").write_text("left by a gate\n", encoding="utf-8")
    (copy.path / "src/code.txt").write_text("changed\n", encoding="utf-8")
    before = fingerprint(root)
    at, swapped = project_bite.Tree.at, []

    def swapping(
        self: project_bite.Tree, path: str, **kwargs: bool
    ) -> AbstractContextManager[tuple[int, str]]:
        if not swapped and path.startswith("src/"):
            swapped.append(path)
            (copy.path / "src").rename(copy.path / "aside")
            (copy.path / "src").symlink_to(root / "src", target_is_directory=True)
        return at(self, path, **kwargs)

    monkeypatch.setattr(project_bite.Tree, "at", swapping)
    with pytest.raises(project_bite.Unprovable, match="reached through a symbolic link"):
        copy.restore()
    assert swapped
    assert fingerprint(root) == before
    assert (root / "src/junk.txt").read_text(encoding="utf-8") == "real\n"


def test_a_file_a_gate_changed_to_the_same_length_with_its_times_put_back_is_restored(
    tmp_path: Path,
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    old = 1_000_000_000_000_000_000
    os.utime(root / "src/code.txt", ns=(old, old))
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    target = copy.path / "src/code.txt"
    assert target.stat().st_mtime_ns == old
    target.write_text("dirty\n", encoding="utf-8")
    os.utime(target, ns=(old, old))
    copy.restore()
    assert target.read_text(encoding="utf-8") == "clean\n"


def test_a_restore_leaves_the_times_of_a_file_no_run_changed(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    old = 1_000_000_000_000_000_000
    os.utime(root / "src/code.txt", ns=(old, old))
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    untouched = copy.path / "src/code.txt"
    changed = copy.path / "tests/one.t"
    changed.write_text("changed\n", encoding="utf-8")
    copy.restore()
    assert changed.read_text(encoding="utf-8") == "a test\n"
    assert untouched.stat().st_mtime_ns == old


def test_a_tracked_file_an_ignore_rule_also_matches_is_restored(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    write(root, "kept.secret", "clean\n")
    git(root, "add", "--force", "kept.secret")
    commit(root, "feat(core): a tracked file the ignore rules match")
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    target = copy.path / "kept.secret"
    target.write_text("dirty\n", encoding="utf-8")
    copy.restore()
    assert target.read_text(encoding="utf-8") == "clean\n"


def test_a_link_standing_where_a_directory_belongs_is_replaced_and_the_real_tree_is_untouched(
    tmp_path: Path,
) -> None:
    root, copy = made_copy(tmp_path)
    (copy.path / "src/code.txt").write_text("changed\n", encoding="utf-8")
    (copy.path / "src").rename(copy.path / "aside")
    (copy.path / "src").symlink_to(root / "src", target_is_directory=True)
    before = fingerprint(root)
    copy.restore()
    assert fingerprint(root) == before
    assert not (copy.path / "src").is_symlink()
    assert (copy.path / "src/code.txt").read_text(encoding="utf-8") == "clean\n"
    assert not (copy.path / "src/junk.txt").exists()


def test_a_tracked_link_a_gate_pointed_elsewhere_is_restored_as_the_link_it_was(
    tmp_path: Path,
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    (root / "src/link").symlink_to("code.txt")
    commit(root, "a link")
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    link = copy.path / "src/link"
    link.unlink()
    link.symlink_to("elsewhere")
    copy.restore()
    assert link.is_symlink()
    assert str(link.readlink()) == "code.txt"


def test_a_repository_setup_made_is_left_as_its_own_history_moved_it(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    setup = (
        "sh -c 'git init -q nested && git -C nested -c user.name=s -c user.email=s@example.invalid"
        " commit -q --allow-empty -m one'"
    )
    copy = project_bite.make_copy(
        root,
        tmp_path / "copy",
        registry=project_bite.Registry(setup=(setup,)),
        shell=project_bite.Shell(),
    )
    nested = copy.path / "nested"
    git(nested, *project_bite.IDENTITY, "commit", "-q", "--allow-empty", "-m", "two")
    moved = git(nested, "rev-parse", "HEAD")
    copy.restore()
    assert git(nested, "rev-parse", "HEAD") == moved


def test_what_stands_in_the_way_of_a_tracked_path_is_replaced_by_it(tmp_path: Path) -> None:
    root, copy = made_copy(tmp_path)
    shutil.rmtree(copy.path / "src")
    (copy.path / "src").write_text("a file where a directory belongs\n", encoding="utf-8")
    (copy.path / "tests/one.t").unlink()
    (copy.path / "tests/one.t").mkdir()
    (copy.path / "tests/one.t/inner").write_text("x\n", encoding="utf-8")
    (copy.path / "gate").unlink()
    (copy.path / "gate").symlink_to(root / "src/junk.txt")
    before = fingerprint(root)
    copy.restore()
    assert fingerprint(root) == before
    assert (copy.path / "src/code.txt").read_text(encoding="utf-8") == "clean\n"
    assert (copy.path / "tests/one.t").read_text(encoding="utf-8") == "a test\n"
    assert (copy.path / "gate").is_file()
    assert not (copy.path / "gate").is_symlink()


def test_a_system_that_cannot_open_a_directory_without_following_a_link_plants_nothing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(project_bite, "DESCRIPTORS", False)
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    before = fingerprint(root)
    assert prove(root) == 1
    assert shown(capsys) == f"{project_bite.UNSUPPORTED}\nbite: red\n"
    assert fingerprint(root) == before


def test_a_copy_whose_name_now_names_another_directory_is_neither_read_nor_written(
    tmp_path: Path,
) -> None:
    copy, real = tmp_path / "copy", tmp_path / "real"
    copy.mkdir()
    real.mkdir()
    tree = project_bite.Tree.pin(copy)
    copy.rename(tmp_path / "aside")
    copy.mkdir()
    with pytest.raises(project_bite.Unprovable, match="no longer the directory the scratch copy"):
        tree.write("x.txt", b"planted\n")
    copy.rmdir()
    copy.symlink_to(real, target_is_directory=True)
    with pytest.raises(OSError, match=str(copy)):
        tree.write("x.txt", b"planted\n")
    assert list(real.iterdir()) == []


def test_a_patch_deletes_a_file_and_a_patch_that_makes_a_link_is_not_planted(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    patches = {
        "delete": "--- a/src/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n",
        "link": "diff --git a/src/link b/src/link\nnew file mode 120000\n--- /dev/null\n"
        "+++ b/src/link\n@@ -0,0 +1 @@\n+code.txt\n\\ No newline at end of file\n",
    }
    for name, text in patches.items():
        write(tmp_path / "repo", f"quality/bites/{name}.patch", text)
    write(tmp_path / "repo", "src/old.txt", "old\n")
    gates = {"lint": 'test -f src/old.txt || { echo "L001 no old"; exit 1; }\ntest ! -e src/link'}
    registry = bite("lint", "deleted", 'patch = "quality/bites/delete.patch"') + bite(
        "lint", "a link", 'patch = "quality/bites/link.patch"'
    )
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: deleted: bites\n" in out
    assert (
        "bite: lint: a link: THE FAULT WAS NOT PLANTED\n  src/link would be a symbolic link or a"
        " submodule, and a fault writes a file\n" in out
    )


def test_the_closing_run_runs_once_for_each_set_of_args_among_the_bites_that_bit(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    log = tmp_path / "runs"
    gate = f'echo "${{2:-none}}" >> {log}\n{LINT}'
    registry = (
        bite("lint", "a", f'{PLANT}\nargs = ["a"]')
        + bite("lint", "b", f'{PLANT}\nargs = ["b"]')
        + bite("lint", "a again", f'{PLANT}\nargs = ["a"]')
        + bite("lint", "c, blind", f'{BLIND}\nargs = ["c"]')
    )
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 1
    assert "bite: lint: c, blind: DOES NOT BITE" in shown(capsys)
    assert log.read_text(encoding="utf-8").split() == [*"aaabbbaaa", "c", "c"]
    log.unlink()
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    try:
        row_spec = project_bite.gate_rows((root / BINDING).read_text(encoding="utf-8"))[0]
        parsed, _ = project_bite.read_registry(registry)
        outcomes = list(copy.prove(row_spec, parsed.bites))
        assert [o.verdict for o in outcomes] == [
            project_bite.Verdict.BITES,
            project_bite.Verdict.BITES,
            project_bite.Verdict.BITES,
            project_bite.Verdict.GREEN,
        ]
        assert log.read_text(encoding="utf-8").split() == [*"aabbaacc", "a", "b"]
    finally:
        copy.close()


def test_a_gate_stopped_during_its_closing_run_prints_no_verdict(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    runs, started = tmp_path / "runs", tmp_path / "started"
    until = int(time.time()) + 60
    gate = (
        f"n=$(($(cat {runs} 2>/dev/null || echo 0) + 1)); echo $n > {runs}\n"
        f'test $n -ge 3 && while [ "$(date +%s)" -lt {until} ]; do touch {started}; sleep 0.05;'
        f" done\n{LINT}"
    )
    root = project(tmp_path / "repo", {"lint": gate}, bite("lint", "a planted word"))

    def interrupt() -> None:
        while not started.exists():
            time.sleep(0.01)
        signal.pthread_kill(threading.main_thread().ident or 0, signal.SIGTERM)

    threading.Thread(target=interrupt, daemon=True).start()
    assert prove(root) == 128 + 15
    assert runs.read_text(encoding="utf-8") == "3\n"
    assert shown(capsys) == "bite: red: interrupted by signal 15\n"


@pytest.mark.parametrize(
    "case",
    [
        ('write = { path = ".gitignore", content = "planted\\n" }', "grep -l planted .gitignore"),
        (
            'replace = { path = "src/.gitattributes", old = "text", new = "planted" }',
            "grep -l planted src/.gitattributes",
        ),
        ('remove = ["src/.gitattributes"]', "test ! -e src/.gitattributes"),
    ],
    ids=["a write over .gitignore", "a replace in .gitattributes", "a remove of .gitattributes"],
)
def test_a_rules_file_that_exists_may_be_changed_or_removed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], case: tuple[str, str]
) -> None:
    fault, red = case
    write(tmp_path / "repo", "src/.gitattributes", "*.txt text\n")
    gate = f'{red} && {{ echo "L001 rules changed"; exit 1; }}; exit 0'
    root = project(
        tmp_path / "repo",
        {"lint": gate},
        bite("lint", "rules", fault) + bite("lint", "blind", BLIND),
    )
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: lint: rules: bites\n" in out
    assert "bite: lint: blind: DOES NOT BITE\n" in out


def test_a_copy_its_directories_cannot_reach_is_red_and_says_why(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    registry = "setup = [\"sh -c 'rm -r .git/info && echo x > .git/info'\"]\n" + bite("lint", "a")
    root = project(tmp_path / "repo", {"lint": LINT}, registry)
    assert prove(root) == 1
    assert shown(capsys) == "[Errno 20] Not a directory: '.git/info'\nbite: red\n"


def test_a_chain_of_links_longer_than_any_real_one_is_refused_though_it_ends_inside_the_copy(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": "exit 0"}, "")
    steps = ["ln -s . l45", *(f"ln -s l{n + 1} l{n}" for n in range(44, 0, -1))]
    setup = json.dumps("sh -c " + shlex.quote(" && ".join(steps)))
    (root / "quality/bites.toml").write_text(
        f"setup = [{setup}]\n" + bite("lint", "f"), encoding="utf-8"
    )
    commit(root, "registry")
    assert prove(root) == 1
    assert "a symbolic link that leads outside the scratch copy" in shown(capsys)


def test_a_rule_a_gate_adds_to_the_exclude_file_does_not_hide_what_it_left_from_the_next_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = (
        "test -e hidden && { echo L001 left behind; exit 1; }\n"
        "echo hidden > .git/info/exclude; echo planted > hidden\n"
        f"{LINT}"
    )
    registry = bite("lint", "first") + bite("lint", "second")
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_a_cell_naming_the_plugin_script_and_a_tool_of_the_repository_is_bound() -> None:
    cell = "`ratchet` plugin `scripts/pins.py` and a linter of our own"
    table = f"# Binding\n\n## Gates\n\n{TABLE}{row('mixed', tool=cell)}\n## Speed\n\n| a |\n"
    assert [(r.gate, r.bound) for r in project_bite.gate_rows(table)] == [("mixed", True)]


def test_a_collection_a_fault_empties_has_no_directory_left_either(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"tests": 'test -d tests || { echo "L001 no directory"; exit 1; }'}
    root = project(tmp_path / "repo", gates, bite("tests", "no tests", 'remove = ["tests/**"]'))
    assert prove(root) == 0
    assert "bite: tests: no tests: bites" in shown(capsys)


def test_a_tracked_file_an_ignore_rule_matches_is_a_file_a_fault_may_change(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = "grep -l planted tracked.secret && { echo L001; exit 1; }; exit 0"
    fault = 'write = { path = "tracked.secret", content = "planted\\n" }'
    root = project(tmp_path / "repo", {"lint": gate}, bite("lint", "tracked", fault))
    write(root, "tracked.secret", "clean\n")
    git(root, "add", "-f", "tracked.secret")
    commit(root, "feat(core): a tracked file an ignore rule matches")
    assert prove(root) == 0
    assert "bite: lint: tracked: bites" in shown(capsys)


def test_what_a_gate_staged_is_not_left_staged_for_the_next_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = (
        'git diff --cached --quiet || { echo "left staged"; exit 1; }\n'
        "echo x > extra.txt; git add extra.txt\n"
        f"{LINT}"
    )
    registry = bite("lint", "first") + bite("lint", "second")
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_a_setup_that_replaces_the_copy_with_another_directory_of_its_name_is_refused(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, "")
    swap = 'd="$PWD"; cd /; mv "$d" "$d.aside" && cp -a "$d.aside" "$d"'
    setup = json.dumps("sh -c " + shlex.quote(swap))
    (root / "quality/bites.toml").write_text(
        f"setup = [{setup}]\n" + bite("lint", "f"), encoding="utf-8"
    )
    commit(root, "registry")
    assert prove(root) == 1
    assert "is no longer the directory the scratch copy was made in" in shown(capsys)


def test_a_patch_fault_rewritten_to_edit_another_file_is_targeted_by_both_files(
    tmp_path: Path,
) -> None:
    root = patched(tmp_path)
    write(root, "quality/bites/p.patch", PATCH_FILE.replace("src/code.txt", "src/other.txt"))
    named_by(project_bite.fault_targets(root, "main"), "src/code.txt", "src/other.txt")


FORMAT_GATE_REJECTS_RECORD = (
    'if [ -z "$2" ]; then\n'
    "  for f in docs/features/*/verdict.json; do\n"
    '    [ -f "$f" ] || continue\n'
    '    if grep -q \'"forcedBy": \\[\' "$f"; then\n'
    '      echo "would reformat $f"; exit 1\n'
    "    fi\n"
    "  done\n"
    "fi\n"
    'target="${2:-src}"\n'
    'if grep -rl planted "$target"; then echo "L001 a planted fault"; exit 1; fi'
)

FORMAT_GATE_SKIPS_RECORD = (
    'target="${2:-src}"\n'
    'if grep -rl planted "$target"; then echo "L001 a planted fault"; exit 1; fi'
)


@pytest.mark.parametrize(
    ("extra_bite", "flags"),
    [
        pytest.param("", (), id="whole"),
        pytest.param('args = ["src/code.txt"]\n', (), id="narrowed"),
        pytest.param('args = ["src/code.txt"]\n', ("--gate", "format"), id="one gate narrowed"),
    ],
)
def test_a_format_gate_that_rejects_a_verdict_record_is_red(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    *,
    extra_bite: str,
    flags: tuple[str, ...],
) -> None:
    fault = 'replace = { path = "src/code.txt", old = "clean", new = "planted" }'
    root = project(
        tmp_path / "repo",
        {"format": FORMAT_GATE_REJECTS_RECORD},
        bite("format", "a planted word", fault) + extra_bite,
    )
    before = state(root)
    assert prove(root, *flags) == 1
    out = shown(capsys)
    assert "bite: format: a planted word: bites\n" in out
    assert "bite: format: accepts verdict record: REJECTS VERDICT RECORD\n" in out
    assert (
        "  the format gate rejects the record the record step writes"
        " (docs/features/<slug>/verdict.json); leave docs/features/*/verdict.json out of the"
        " format gate\n" in out
    )
    assert "would reformat docs/features/ratchet-verdict-format-check/verdict.json\n" in out
    assert "bite: red: 1 of 1 faults bit, over 1 gates in " in out
    assert state(root) == before


def test_a_format_gate_that_rejects_a_verdict_record_is_red_on_changed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(
        tmp_path / "repo",
        {"format": FORMAT_GATE_REJECTS_RECORD},
        bite("format", "a planted word"),
    )
    replaced(root, BINDING, "## Speed", "## What each gate reads\n\n- format: lint.cfg\n\n## Speed")
    write(root, "guards/manifest.toml", MANIFEST)
    write(root, "lint.cfg", "rules = all\n")
    commit(root, "feat(core): a manifest")
    branch(root)
    write(root, "lint.cfg", "rules = format\n")
    commit(root, "chore(core): touch config")
    assert prove(root, "--changed") == 1
    out = shown(capsys)
    assert "bite: format: accepts verdict record: REJECTS VERDICT RECORD\n" in out


def test_a_format_gate_that_skips_verdict_records_stays_green(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    fault = 'replace = { path = "src/code.txt", old = "clean", new = "planted" }'
    root = project(
        tmp_path / "repo",
        {"format": f"sleep 0.2\n{FORMAT_GATE_SKIPS_RECORD}"},
        bite("format", "a planted word", fault) + 'args = ["src/code.txt"]\n',
    )
    write(root, "quality/thresholds.toml", ceilings(tier0=0.05))
    write(root, "docs/features/ratchet-verdict-format-check/verdict.json", "{}\n")
    commit(root, "feat(core): thresholds and existing verdict")
    write(root, "src/extra.txt", "clean\n")
    assert prove(root) == 0
    out = shown(capsys)
    assert "bite: format: a planted word: bites\n" in out
    assert "bite: format: accepts verdict record: accepts verdict record\n" in out
    assert "bite: slow:" not in out
    assert "bite: green: 1 of 1 faults bit, over 1 gates in " in out
    assert [(r["gate"], r["bite"]) for r in recorded(root)] == [("format", "a planted word")]
    assert (root / "docs/features/ratchet-verdict-format-check/verdict.json").read_text() == "{}\n"
    assert not (root / "docs/features/ratchet-verdict-format-check-2").exists()


def test_a_format_gate_red_before_the_verdict_record_reports_red_before(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    whole_red = project(
        tmp_path / "whole",
        {"format": "echo already unformatted; exit 1"},
        bite("format", "a planted word"),
    )
    assert prove(whole_red) == 1
    out_whole = shown(capsys)
    assert "bite: format: accepts verdict record: RED BEFORE THE FAULT\n" in out_whole
    assert "REJECTS VERDICT RECORD" not in out_whole

    narrowed_gate = (
        f'if [ -z "$2" ]; then echo "other.txt unformatted"; exit 1; fi\n{FORMAT_GATE_SKIPS_RECORD}'
    )
    narrowed_red = project(
        tmp_path / "narrowed",
        {"format": narrowed_gate},
        bite("format", "a planted word") + 'args = ["src"]\n',
    )
    assert prove(narrowed_red) == 1
    out_narrowed = shown(capsys)
    assert "bite: format: a planted word: bites\n" in out_narrowed
    assert "bite: format: accepts verdict record: RED BEFORE THE FAULT\n" in out_narrowed
    assert "other.txt unformatted\n" in out_narrowed
    assert "REJECTS VERDICT RECORD" not in out_narrowed


def test_a_format_gate_that_times_out_on_the_verdict_record_reports_timed_out(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate = f"if [ -d docs/features ]; then sleep 5; fi\n{FORMAT_GATE_SKIPS_RECORD}"
    root = project(tmp_path / "repo", {"format": gate}, bite("format", "a planted word"))
    assert prove(root, "--limit", "0.5") == 1
    out = shown(capsys)
    assert "bite: format: a planted word: bites\n" in out
    assert "bite: format: accepts verdict record: TIMED OUT\n" in out
    assert "bite: timed out after 0.5s\n" in out


@pytest.mark.parametrize(
    "tool",
    ["none: nothing to format; ADR 0001", "later: code:source"],
    ids=["none", "later"],
)
def test_an_unbound_format_gate_stays_green(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], tool: str
) -> None:
    rows = row("lint") + row("format", tool=tool)
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"), rows=rows)
    assert prove(root) == 0
    out = shown(capsys)
    assert "accepts verdict record" not in out
    assert "bite: green: 1 of 1 faults bit, over 1 gates in " in out


def test_the_verdict_record_written_for_format_check_matches_merge_ready_record(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    captured = tmp_path / "captured.json"
    gate = (
        f'for f in docs/features/*/verdict.json; do [ -f "$f" ] && cp "$f" {captured}; done\n'
        f"{FORMAT_GATE_SKIPS_RECORD}"
    )
    root = project(tmp_path / "repo", {"format": gate}, bite("format", "a planted word"))
    assert prove(root) == 0
    assert "bite: format: accepts verdict record: accepts verdict record\n" in shown(capsys)
    raw = captured.read_text(encoding="utf-8")
    assert '"forcedBy": [\n    "smoke",\n    "lint"\n  ]' in raw
    parsed = json.loads(raw)
    assert parsed["schema"] == 1
    assert parsed["verdict"] == "approve"
    assert parsed["forcedBy"] == ["smoke", "lint"]
    assert parsed["tree"] == git(root, "rev-parse", "HEAD^{tree}")
    expected = json.dumps(parsed, indent=2, sort_keys=True) + "\n"
    assert raw == expected


def test_a_format_verdict_record_check_that_cannot_plant_reports_not_planted(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(
        tmp_path / "repo",
        {"format": FORMAT_GATE_SKIPS_RECORD},
        bite("format", "a planted word"),
    )

    def fail_write(
        _root: Path, _text: str, *, allow_dirty: bool = False, out: io.StringIO | None = None
    ) -> int:
        del allow_dirty
        print("record: refused in test", file=out)
        return 1

    monkeypatch.setattr(gatelib, "write_record", fail_write)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: format: accepts verdict record: THE FAULT WAS NOT PLANTED\n" in out
    assert "  record: refused in test\n" in out


def test_swapping_copy_git_dir_for_symlink_never_writes_to_real_repository(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    before_head = git(root, "rev-parse", "HEAD")
    before_root = fingerprint(root)
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    aside_git = tmp_path / "aside_git"
    (copy.path / ".git").rename(aside_git)
    (copy.path / ".git").symlink_to(root / ".git", target_is_directory=True)
    bite_spec = project_bite.Bite(
        "lint",
        "committed",
        "L001",
        project_bite.Write("src/_bite.txt", "planted\n"),
        commit=True,
    )
    bite_spec.plant(copy.tree)
    assert git(root, "rev-parse", "HEAD") == before_head
    assert fingerprint(root) == before_root
    assert git(tmp_path, "--git-dir", str(aside_git), "log", "-1", "--format=%s") == (
        "test(bite): committed"
    )

    swap = f"mv .git ../{aside_git.name}2 && ln -s {shlex.quote(str(root / '.git'))} .git"
    (root / "quality/bites.toml").write_text(
        f"setup = [{json.dumps('sh -c ' + shlex.quote(swap))}]\n" + bite("lint", "a planted word"),
        encoding="utf-8",
    )
    commit(root, "swap git dir in setup")
    expected_head = git(root, "rev-parse", "HEAD")
    assert prove(root) == 1
    assert not (root / ".git/bite-index").exists()
    assert git(root, "rev-parse", "HEAD") == expected_head
    assert "reached through a symbolic link" in shown(capsys)


def test_rewrite_with_same_size_and_mtime_between_clear_and_diff_is_still_restored(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    old = (int(time.time()) - 10) * 10**9
    os.utime(root / "src/code.txt", ns=(old, old))
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    (copy.path / "junk.txt").write_text("untracked\n", encoding="utf-8")
    real_clear = project_bite.Tree.clear

    def tamper_during_clear(self: project_bite.Tree, path: str) -> None:
        real_clear(self, path)
        if path == "junk.txt":
            target = copy.path / "src/code.txt"
            target.write_text("dirty\n", encoding="utf-8")
            os.utime(target, ns=(old, old))

    monkeypatch.setattr(project_bite.Tree, "clear", tamper_during_clear)
    while time.time() % 1 > 0.5:
        time.sleep(0.05)
    os.utime(copy.path / "src/code.txt", ns=(old, old))
    copy.restore()
    assert (copy.path / "src/code.txt").read_text(encoding="utf-8") == "clean\n"


@pytest.mark.parametrize("kind", ["file", "symlink"])
def test_ignored_parent_replaced_by_file_or_symlink_refuses_with_blocking_path(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], kind: str
) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "kept.txt").write_text("outside\n", encoding="utf-8")
    replace_dir = (
        "echo blocker > dir.secret"
        if kind == "file"
        else f"ln -s {shlex.quote(str(outside))} dir.secret"
    )
    gate = f"rm -rf dir.secret && {replace_dir}\n{LINT}"
    root = project(tmp_path / "repo", {"lint": gate}, bite("lint", "a planted word"))
    write(root, "dir.secret/kept.txt", "tracked\n")
    git(root, "add", "--force", "dir.secret/kept.txt")
    commit(root, "feat(core): tracked file in ignored directory")
    assert prove(root) == 1
    out = shown(capsys)
    assert "dir.secret" in out
    assert "dir.secret/kept.txt" in out
    assert ("file" if kind == "file" else "symbolic link") in out
    assert "standing where a directory is needed" in out
    assert (outside / "kept.txt").read_text(encoding="utf-8") == "outside\n"


def test_git_fallback_when_proc_fd_is_unavailable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(project_bite, "PROC_FD", tmp_path / "missing-proc-fd")
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    assert prove(root) == 0
    assert "bite: lint: a planted word: bites" in shown(capsys)


def test_tree_pin_repo_cleanup_and_descriptor_checks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    plain = tmp_path / "plain"
    plain.mkdir()
    with pytest.raises(FileNotFoundError):
        project_bite.Tree.pin_repo(plain)
    tree = project_bite.Tree.pin(plain)
    tree.close()
    monkeypatch.setattr(project_bite, "DESCRIPTORS", False)
    with pytest.raises(project_bite.Unprovable, match="without following a link"):
        tree.read("x.txt")


def test_environment_strips_all_repository_variables(monkeypatch: pytest.MonkeyPatch) -> None:
    for var in project_bite.gatelib.REPOSITORY_VARIABLES:
        monkeypatch.setenv(var, "/somewhere/foreign-repo")
    env = project_bite.environment()
    assert not any(var in env for var in project_bite.gatelib.REPOSITORY_VARIABLES)


def test_deleted_tracked_link_is_restored(tmp_path: Path) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, None)
    (root / "src/link").symlink_to("code.txt")
    commit(root, "feat(core): a tracked link")
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    (copy.path / "src/link").unlink()
    copy.restore()
    assert (copy.path / "src/link").is_symlink()
    assert str((copy.path / "src/link").readlink()) == "code.txt"
    copy.close()


def test_plants_outside_git_read_reads_stray_and_stopped_prove(tmp_path: Path) -> None:
    plain = tmp_path / "plain"
    plain.mkdir()
    assert project_bite.plants(plain, project_bite.Registry()) == ([], [])
    _, strays = project_bite.read_reads("\n## What each gate reads\n- lint: a.py\nstray line\n")
    assert strays == ["stray line"]

    root = project(tmp_path / "repo", {"lint": LINT}, None)
    copy = project_bite.make_copy(
        root, tmp_path / "copy", registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    row = project_bite.Row("q", "tool", "0", "sh gate lint")
    bite_spec = project_bite.Bite("lint", "first", "L001", project_bite.Write("src/x.txt", "p"))
    copy.shell.stopped = True
    assert list(copy.prove(row, [bite_spec])) == []
    assert list(copy.prove(row, [])) == []
    copy.close()


def test_an_edited_file_targeted_by_one_fault_proves_only_that_fault(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    registry = (
        bite("lint", "first", 'replace = { path = "src/code.txt", old = "clean", new = "planted" }')
        + bite(
            "lint",
            "second",
            'replace = { path = "src/other.txt", old = "clean", new = "planted" }',
        )
        + bite("tests", "other")
        + bite("slow", WORD)
    )
    root = targeted(tmp_path, registry=registry, files={"src/other.txt": "clean\n"})
    replaced(root, "src/code.txt", "clean\n", "clean\nmore\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[0] == "bite: a gate may have changed (src/code.txt)"
    assert out[1] == "bite: lint: src/code.txt is changed by bite `first`"
    assert [line for line in out if line.endswith(": bites")] == ["bite: lint: first: bites"]
    assert out[-1].startswith("bite: green: 1 of 1 faults bit, over 1 gates in ")


@pytest.mark.parametrize(
    "kind",
    ["gate row", "suites row", "registry entry", "patch", "mapped tool config"],
)
def test_a_gate_definition_change_proves_all_faults_of_that_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], kind: str
) -> None:
    if kind == "suites row":
        gates = {**GATES, "tests-changed": LINT}
        rows = GATE_ROWS + row("tests-changed", "1")
        second = 'write = { path = "src/b.txt", content = "planted\\n" }'
        registry = (
            registry_of() + bite("tests-changed", "first") + bite("tests-changed", "second", second)
        )
        root = project(tmp_path / "repo", gates, registry, rows=rows)
        replaced(root, BINDING, "## Speed", f"{SUITES}\n## Speed")
        write(root, "guards/manifest.toml", COMMANDS_MANIFEST)
        commit(root, "feat(core): suites")
        branch(root)
        replaced(root, BINDING, "`tests/**`", "`t/**`")
        target_gate = "tests-changed"
    else:
        first = (
            bite("lint", "first", 'patch = "quality/bites/p.patch"')
            if kind == "patch"
            else bite("lint", "first")
        )
        registry = (
            first
            + bite("lint", "second", 'write = { path = "src/b.txt", content = "planted\\n" }')
            + bite("tests", WORD)
            + bite("slow", WORD)
        )
        inserts = with_reads("- lint: lint.cfg\n- tests: src/**\n")
        root = targeted(
            tmp_path,
            registry=registry,
            inserts=inserts,
            files={"quality/bites/p.patch": PATCH_FILE},
        )
        if kind == "gate row":
            replaced(root, BINDING, "| lint | a tool | 0 |", "| lint | a tool | 1 |")
        elif kind == "registry entry":
            replaced(root, REGISTRY, 'expect = "L001"', 'expect = "L001 a planted"')
        elif kind == "patch":
            write(root, "quality/bites/p.patch", PATCH_FILE.replace("+planted", "+planted again"))
        else:
            write(root, "lint.cfg", "changed\n")
        target_gate = "lint"
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    ran = sorted(line.split(": bites")[0] for line in out if line.endswith(": bites"))
    assert ran == [f"bite: {target_gate}: first", f"bite: {target_gate}: second"]
    assert out[-1].startswith("bite: green: 2 of 2 faults bit, over 1 gates in ")


@pytest.mark.parametrize(
    "case",
    [
        ("binding prose", f"{BINDING} changed outside its gate rows, which a gate may read"),
        ("unmapped tool config", "lint.cfg changed, and no bullet names it"),
        ("justfile", "the justfile changed, and its recipes are code the proof cannot read"),
        ("guard path", "scripts/check.sh changed, and no record says which gate runs it"),
        ("fitness path", "lint.cfg changed, and no record says which gate reads it"),
        ("setup", f"{REGISTRY} changed `setup` or `include`, which every copy holds"),
        (
            "unnamed patch",
            (
                "quality/bites/helper.sh is under quality/bites/ and no bite names it as its"
                " patch, so setup may run it"
            ),
        ),
        (
            "ignore rules",
            ".gitignore changed, and the proof reads the ignore rules when it plants a fault",
        ),
    ],
)
def test_unmapped_causes_print_deferred_and_prove_nothing(
    tmp_path: Path, scratch: Path, *, capsys: pytest.CaptureFixture[str], case: tuple[str, str]
) -> None:
    kind, why = case
    fitness = '[[group]]\nname = "fitness"\nreason = "A fitness test."\npaths = ["lint.cfg"]\n'
    files = {
        "justfile": JUSTFILE,
        "quality/bites/helper.sh": "echo setup\n",
        **({"guards/manifest.toml": COMMANDS_MANIFEST + fitness} if kind == "fitness path" else {}),
    }
    inserts = with_reads("- lint: src/**\n- tests: src/**\n")
    root = targeted(tmp_path, inserts=inserts, files=files)
    if kind == "binding prose":
        replaced(root, BINDING, "| a | b |", "| a | c |")
    elif kind in ("unmapped tool config", "fitness path"):
        write(root, "lint.cfg", "changed\n")
    elif kind == "justfile":
        replaced(root, "justfile", "echo prepare", "echo prepared")
    elif kind == "guard path":
        write(root, "scripts/check.sh", "changed\n")
    elif kind == "setup":
        write(root, REGISTRY, 'setup = ["true"]\n\n' + (root / REGISTRY).read_text())
    elif kind == "unnamed patch":
        write(root, "quality/bites/helper.sh", "echo changed\n")
    else:
        write(root, ".gitignore", "ignored/\n*.secret\nbuild/\n")
    assert prove(root, "--changed") == 0
    out = shown(capsys)
    assert f"bite: deferred: {why}; leaving the whole proof to bite-all\n" in out
    assert out.endswith(NOTHING)
    assert "bite: fallback" not in out
    assert ": bites" not in out
    assert list(scratch.iterdir()) == []


def test_a_mixed_change_proves_only_targeted_faults_and_defers_unmapped_causes(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {**GATES, "extra": LINT}
    rows = GATE_ROWS + row("extra", "1")
    registry = (
        bite("lint", "j1", 'replace = { path = "justfile", old = "prep1", new = "planted1" }')
        + bite("lint", "j2", 'replace = { path = "justfile", old = "prep2", new = "planted2" }')
        + bite("lint", "other lint")
        + bite("tests", "j3", 'replace = { path = "justfile", old = "prep3", new = "planted3" }')
        + bite("tests", "other tests")
        + bite("slow", "j4", 'replace = { path = "justfile", old = "prep4", new = "planted4" }')
        + bite("extra", "other extra")
    )
    just = (
        "lint:\n    sh gate lint\n"
        "tests:\n    sh gate tests\n"
        "slow:\n    sh gate slow\n"
        "extra:\n    sh gate extra\n"
        "prepare:\n    echo prep1\n    echo prep2\n    echo prep3\n    echo prep4\n    echo tail\n"
    )
    gates_with_just = {
        name: f'if grep -q planted justfile; then echo "L001 a planted fault"; exit 1; fi\n{body}'
        for name, body in gates.items()
    }
    root = project(tmp_path / "repo", gates_with_just, registry, rows=rows)
    write(root, "guards/manifest.toml", COMMANDS_MANIFEST)
    write(root, "justfile", just)
    commit(root, "feat(core): justfile and faults")
    branch(root)
    replaced(root, "justfile", "echo tail", "echo tailed")
    assert prove(root, "--changed") == 0
    out = shown(capsys)
    ran = sorted(line.split(": bites")[0] for line in out.splitlines() if line.endswith(": bites"))
    assert ran == ["bite: lint: j1", "bite: lint: j2", "bite: tests: j3"]
    deferred_why = "the justfile changed, and its recipes are code the proof cannot read"
    assert f"bite: deferred: {deferred_why}" in out
    assert "bite: slow: justfile is changed by bite `j4`; a gate of tier 2" in out
    assert "bite: fallback" not in out
    assert "bite: green: 3 of 3 faults bit, over 2 gates in " in out


def test_a_mixed_binding_or_setup_edit_proves_changed_gate_and_defers_unmapped(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    registry = (
        bite("lint", "first")
        + bite("lint", "second", 'write = { path = "src/b.txt", content = "planted\\n" }')
        + bite("tests", WORD)
        + bite("slow", WORD)
    )
    root = targeted(tmp_path, registry=registry)
    replaced(root, BINDING, "| a | b |", "| a | c |")
    replaced(root, BINDING, "| lint | a tool | 0 |", "| lint | a tool | 1 |")
    assert prove(root, "--changed") == 0
    out = shown(capsys)
    ran = sorted(line.split(": bites")[0] for line in out.splitlines() if line.endswith(": bites"))
    assert ran == ["bite: lint: first", "bite: lint: second"]
    assert (
        f"bite: deferred: {BINDING} changed outside its gate rows, which a gate may read;"
        " leaving the whole proof to bite-all\n" in out
    )
    assert "bite: fallback" not in out

    (tmp_path / "r2").mkdir()
    root2 = targeted(tmp_path / "r2", registry=registry)
    write(
        root2,
        REGISTRY,
        'setup = ["true"]\n\n'
        + (root2 / REGISTRY).read_text().replace('expect = "L001"', 'expect = "L001 a planted"', 1),
    )
    assert prove(root2, "--changed") == 0
    out2 = shown(capsys)
    ran2 = sorted(
        line.split(": bites")[0] for line in out2.splitlines() if line.endswith(": bites")
    )
    assert ran2 == ["bite: lint: first", "bite: lint: second"]
    setup_why = f"{REGISTRY} changed `setup` or `include`, which every copy holds"
    assert f"bite: deferred: {setup_why}" in out2
    assert "bite: fallback" not in out2


def test_a_moved_plugin_pin_with_binding_prose_still_forces_every_tier0_and_tier1_gate(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = targeted(tmp_path, inserts=f"{PIN}\n")
    replaced(root, BINDING, PIN, PIN.replace("0.1.0", "0.2.0"))
    replaced(root, BINDING, "| a | b |", "| a | c |")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert out[1] == every("the plugin pin changed, and the plugin supplies gates")
    assert "bite: deferred:" not in "\n".join(out)
    assert proved(out) == ["lint", "tests"]


@pytest.mark.parametrize("with_prose", [False, True], ids=["pin alone", "pin with binding prose"])
def test_a_moved_plugin_pin_writes_forced_on_every_fault_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, with_prose: bool
) -> None:
    monkeypatch.setenv("RATCHET_RUN", "run-forced")
    registry = (
        bite("lint", "first") + bite("lint", "second") + bite("tests", WORD) + bite("slow", WORD)
    )
    root = targeted(tmp_path, registry=registry, inserts=f"{PIN}\n")
    replaced(root, BINDING, PIN, PIN.replace("0.1.0", "0.2.0"))
    if with_prose:
        replaced(root, BINDING, "| a | b |", "| a | c |")
    assert prove(root, "--changed") == 0
    found = recorded(root)
    assert sorted((r["gate"], r["bite"]) for r in found) == [
        ("lint", "first"),
        ("lint", "second"),
        ("tests", WORD),
    ]
    assert all(r["forced"] == {"cause": "plugin-pin", "record": "ADR 0069"} for r in found)
    assert {r["run"] for r in found} == {"run-forced"}
    assert all(r["tree"] for r in found)


@pytest.mark.parametrize(
    "case",
    ["prose and row", "targeted fault", "full proof"],
    ids=["binding prose with pin unchanged", "targeted fault", "non-changed full proof"],
)
def test_non_forced_proofs_omit_forced_from_fault_records(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    monkeypatch.setenv("RATCHET_RUN", "run-plain")
    replace_fault = 'replace = { path = "src/code.txt", old = "clean", new = "planted" }'
    registry = bite("lint", WORD, replace_fault) + bite("tests", WORD)
    if case == "full proof":
        root = project(tmp_path / "repo", {"lint": LINT, "tests": LINT}, registry)
        flags: tuple[str, ...] = ()
    else:
        root = targeted(tmp_path, registry=registry + bite("slow", WORD), inserts=f"{PIN}\n")
        if case == "prose and row":
            replaced(root, BINDING, "| a | b |", "| a | c |")
            replaced(root, BINDING, "| lint | a tool | 0 |", "| lint | a tool | 1 |")
        else:
            replaced(root, "src/code.txt", "clean\n", "clean\nmore\n")
        flags = ("--changed",)
    assert prove(root, *flags) == 0
    found = recorded(root)
    assert found
    assert all("forced" not in r for r in found)
    assert {r["run"] for r in found} == {"run-plain"}
    assert all(r["tree"] for r in found)


def test_a_binding_prose_edit_alone_writes_no_timing_record(tmp_path: Path) -> None:
    root = targeted(tmp_path, inserts=f"{PIN}\n")
    replaced(root, BINDING, "| a | b |", "| a | c |")
    assert prove(root, "--changed") == 0
    assert not (root / runrecord.TIMING).exists()


def test_faults_of_one_gate_share_lanes_and_keep_schedule_and_green_checks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    log, mark = tmp_path / "log", tmp_path / "mark"
    mark.mkdir()
    monkeypatch.setenv("LOG", str(log))
    monkeypatch.setenv("MARK", str(mark))
    concurrent_free = (
        'printf "+ free %s\\n" "${RATCHET_JOBS:-unset}" >> "$LOG"\n'
        'if [ ! -e "$MARK/free-a" ]; then touch "$MARK/free-a"; n=0;'
        ' while [ ! -e "$MARK/free-b" ] && [ "$n" -lt 40 ];'
        " do sleep 0.05; n=$((n+1)); done;"
        ' else touch "$MARK/free-b"; sleep 0.1; fi\n'
        'printf "%s\\n" "- free" >> "$LOG"\n' + LINT
    )
    gates = {
        "free": concurrent_free,
        "timed": logged("timed"),
        "first": logged("first"),
        "second": logged("second"),
    }
    registry = (
        bite("free", "f1")
        + bite("free", "f2", 'write = { path = "src/b.txt", content = "planted\\n" }')
        + bite("timed", "t1")
        + bite("timed", "t2", 'write = { path = "src/c.txt", content = "planted\\n" }')
        + bite("first", "a1")
        + bite("first", "a2", 'write = { path = "src/d.txt", content = "planted\\n" }')
        + bite("second", "s1")
    )
    root = project(tmp_path / "repo", gates, registry, speed=SCHEDULE)
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "2"]) == 0
    out = shown(capsys)
    assert "bite: green: 7 of 7 faults bit, over 4 gates in " in out
    met, _ = ran_with(log)
    assert frozenset({"free"}) in met
    assert frozenset({"timed"}) not in met
    assert frozenset({"first"}) not in met

    leaky = (
        "test -f ignored/seen && { echo L001 still red; exit 1; }\n"
        "grep -rl planted src && { mkdir -p ignored; touch ignored/seen; echo L001; exit 1; }\n"
        "exit 0"
    )
    leaky_reg = bite(
        "lint", "clean", 'write = { path = "tests/x.txt", content = "x\\n" }', expect="x"
    ) + bite("lint", "leaky")
    leaky_root = project(tmp_path / "leaky", {"lint": leaky}, leaky_reg)
    assert project_bite.main(["project_bite.py", "--root", str(leaky_root), "--jobs", "2"]) == 1
    assert "bite: lint: leaky: NOT PROVEN" in shown(capsys)

    fmt_reg = (
        bite("format", "one")
        + bite("format", "two", 'write = { path = "src/b.txt", content = "planted\\n" }')
        + 'args = ["src"]\n'
    )
    fmt_root = project(tmp_path / "fmt", {"format": FORMAT_GATE_SKIPS_RECORD}, fmt_reg)
    assert project_bite.main(["project_bite.py", "--root", str(fmt_root), "--jobs", "2"]) == 0
    fmt_out = shown(capsys)
    assert fmt_out.count("accepts verdict record: accepts verdict record") == 1
    assert "bite: green: 2 of 2 faults bit, over 1 gates in " in fmt_out


def test_a_staged_fault_is_in_the_index_for_one_run_only(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    staged_gate = (
        'test -z "$(git diff)" || { echo "unexpected unstaged"; exit 1; }\n'
        "status=$(git diff --cached --name-status)\n"
        "diff=$(git diff --cached)\n"
        'if printf "%s" "$status" | grep -q "A\tsrc/_bite.txt" && '
        'printf "%s" "$diff" | grep -q "+planted"; then\n'
        '  echo "S001 staged write"; exit 1\n'
        "fi\n"
        'if printf "%s" "$status" | grep -q "M\tsrc/code.txt" && '
        'printf "%s" "$diff" | grep -q "+planted"; then\n'
        '  echo "S002 staged replace"; exit 1\n'
        "fi\n"
        'if printf "%s" "$status" | grep -q "D\ttests/one.t" && '
        'printf "%s" "$diff" | grep -q -- "-a test"; then\n'
        '  echo "S003 staged remove"; exit 1\n'
        "fi\n"
        'if printf "%s" "$status" | grep -q "M\tsrc/patch.txt" && '
        'printf "%s" "$diff" | grep -q "+planted"; then\n'
        '  echo "S004 staged patch"; exit 1\n'
        "fi\n"
        'git diff --cached --quiet || { echo "unexpected staged"; exit 1; }\n'
    )
    later_gate = (
        'test -z "$(git status --porcelain)" && git diff --cached --quiet && '
        'test -f tests/one.t && test "$(cat src/code.txt)" = clean\n'
        f"{LINT}"
    )
    registry = (
        bite("staged", "a write", f"{PLANT}\nstage = true", expect="S001 staged write")
        + bite(
            "staged",
            "a replace",
            'replace = { path = "src/code.txt", old = "clean", new = "planted" }\nstage = true',
            expect="S002 staged replace",
        )
        + bite(
            "staged",
            "a remove",
            'remove = ["tests/one.t"]\nstage = true',
            expect="S003 staged remove",
        )
        + bite(
            "staged",
            "a patch",
            'patch = "quality/bites/p.patch"\nstage = true',
            expect="S004 staged patch",
        )
        + bite("later", "a planted word")
    )
    patch = "--- a/src/patch.txt\n+++ b/src/patch.txt\n@@ -1 +1 @@\n-clean\n+planted\n"
    write(tmp_path / "repo", "src/patch.txt", "clean\n")
    write(tmp_path / "repo", "quality/bites/p.patch", patch)
    root = project(tmp_path / "repo", {"staged": staged_gate, "later": later_gate}, registry)
    before = state(root)
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 5
    assert state(root) == before


def test_changing_stage_in_registry_triggers_changed_proof(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "staged": 'if git diff --cached | grep -q planted; then echo "L001"; exit 1; fi',
        "tests": LINT,
    }
    registry = bite("staged", "one") + bite("tests", "two")
    root = project(tmp_path / "repo", gates, registry)
    write(root, "guards/manifest.toml", COMMANDS_MANIFEST)
    commit(root, "feat(core): a manifest")
    branch(root)
    replaced(root, REGISTRY, 'expect = "L001"', 'expect = "L001"\nstage = true')
    commit(root, "test(bite): stage staged fault")
    assert prove(root, "--changed") == 0
    out = shown(capsys).splitlines()
    assert "bite: staged: bite `one` changed" in out
    assert proved(out) == ["staged"]


def test_a_gate_that_exits_3_never_counts_as_biting_and_fails_before_or_after_fault(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "unjudged": 'if grep -rl planted src; then echo "L001"; exit 3; fi',
        "unjudged_before": "echo cannot set up; exit 3",
        "format": "echo cannot judge format; exit 3",
    }
    registry = (
        bite("unjudged", "on fault")
        + bite("unjudged_before", "before fault")
        + bite("format", "a planted word")
    )
    root = project(tmp_path / "repo", gates, registry)
    assert prove(root) == 1
    out = shown(capsys)
    assert "bite: unjudged: on fault: COULD NOT JUDGE (exit 3)\n" in out
    assert "the gate could not judge with the fault planted (exit 3)" in out
    before_msg = "COULD NOT JUDGE BEFORE THE FAULT (exit 3)"
    assert f"bite: unjudged_before: before fault: {before_msg}\n" in out
    assert f"bite: format: a planted word: {before_msg}\n" in out
    assert f"bite: format: accepts verdict record: {before_msg}\n" in out
    assert "bite: red: 0 of 3 faults bit, over 3 gates in " in out


def test_bite_copy_seeds_moved_cache_and_keeps_it_across_restore(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {
        "build": f"test -f .build-cache/warm.o && echo extra > .build-cache/extra.o\n{LINT}",
        "lint": f"test -f .build-cache/warm.o && test -f .build-cache/extra.o\n{LINT}",
    }
    speed = "- Build: gate `build`; caches `.build-cache`; cold 60s; warm 5s; reuse moved\n"
    registry = bite("build", "a planted word") + bite("lint", "a planted word")
    repo = tmp_path / "repo"
    write(repo, ".build-cache/warm.o", "warm\n")
    root = project(repo, gates, registry, speed=speed)
    write(root, ".gitignore", "ignored/\n*.secret\n.build-cache/\n")
    commit(root, "chore: ignore build cache")
    assert prove(root) == 0
    assert shown(capsys).count(": bites\n") == 2


def test_bite_copy_passes_shared_build_env_to_setup_and_gate_commands(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gates = {"build": f'test -d "$SHARED_CACHE" && test -f "$SHARED_CACHE/ready"\n{LINT}'}
    speed = (
        "- Build: gate `build`; caches `.build-cache`; cold 60s; warm 5s;"
        " reuse shared `SHARED_CACHE=.shared-cache`\n"
    )
    registry = 'setup = ["sh -c \'touch \\"$SHARED_CACHE/ready\\"\'"]\n' + bite(
        "build", "a planted word"
    )
    root = project(tmp_path / "repo", gates, registry, speed=speed)
    assert prove(root) == 0
    assert "bite: build: a planted word: bites" in shown(capsys)
    assert (root / ".shared-cache" / "ready").is_file()


def test_execute_lanes_schedules_slowest_recorded_and_heaviest_faults_first(tmp_path: Path) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    timing = root / ".ratchet/timing.jsonl"
    timing.parent.mkdir(parents=True)
    timing.write_text(
        '{"kind":"fault","gate":"fast","bite":"quick","seconds":0.4,"narrowed":true}\n'
        '{"kind":"fault","gate":"slow","bite":"heavy","seconds":12.5,"narrowed":true}\n',
        encoding="utf-8",
    )
    fault = project_bite.Write("src/a.txt", "x")
    tasks = [
        (
            project_bite.Row("q1", "t", "1", "just fast"),
            [project_bite.Bite("fast", "quick", "E", fault, args=("a",))],
        ),
        (
            project_bite.Row("q2", "t", "1", "just whole"),
            [project_bite.Bite("whole", "unrecorded", "E", fault, whole="needs tree")],
        ),
        (
            project_bite.Row("q3", "t", "1", "just slow"),
            [project_bite.Bite("slow", "heavy", "E", fault, args=("b",))],
        ),
        (project_bite.Row("q4", "t", "1", "just empty"), []),
    ]
    assert project_bite.task_order(root, tasks) == [2, 0, 1, 3]


def test_single_lane_preserves_input_order_despite_recorded_timings(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(
        tmp_path / "repo",
        {"alpha": LINT, "beta": LINT},
        bite("alpha", "first") + bite("beta", "second"),
    )
    timing = root / ".ratchet/timing.jsonl"
    timing.parent.mkdir(parents=True, exist_ok=True)
    timing.write_text(
        '{"kind":"fault","gate":"alpha","bite":"first","seconds":0.1,"narrowed":true}\n'
        '{"kind":"fault","gate":"beta","bite":"second","seconds":10.0,"narrowed":true}\n',
        encoding="utf-8",
    )
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "1"]) == 0
    out = capsys.readouterr().out
    assert out.index("bite: alpha: first: bites") < out.index("bite: beta: second: bites")


def test_consecutive_same_gate_faults_reuse_previous_clean_run_and_recheck_after(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    counter = tmp_path / "runs.log"
    gate = f'echo x >> "{counter}"; if grep -rl planted src; then echo "L001"; exit 1; fi'
    registry = bite("lint", "one", 'write = { path = "src/a.txt", content = "planted\\n" }') + bite(
        "lint", "two", 'write = { path = "src/b.txt", content = "planted\\n" }'
    )
    root = project(tmp_path / "repo", {"lint": gate}, registry)
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "1"]) == 0
    out = shown(capsys)
    assert "bite: lint: one: bites" in out
    assert "bite: lint: two: bites" in out
    assert len(counter.read_text(encoding="utf-8").splitlines()) == 5

    multi = tmp_path / "multi"
    multi_reg = (
        bite("alpha", "one", 'write = { path = "src/a1.txt", content = "planted\\n" }')
        + bite("alpha", "two", 'write = { path = "src/a2.txt", content = "planted\\n" }')
        + bite("beta", "one", 'write = { path = "src/b1.txt", content = "planted\\n" }')
        + bite("beta", "two", 'write = { path = "src/b2.txt", content = "planted\\n" }')
    )
    multi_root = project(multi, {"alpha": LINT, "beta": LINT}, multi_reg)
    assert project_bite.main(["project_bite.py", "--root", str(multi_root), "--jobs", "2"]) == 0
    assert shown(capsys).count(": bites\n") == 4


def test_make_copy_reuses_matching_expected_entries_and_recomputes_on_mismatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = project(tmp_path / "repo", {"lint": LINT}, bite("lint", "a planted word"))
    shell = project_bite.Shell()
    first = project_bite.make_copy(
        root, tmp_path / "copy-0", registry=project_bite.Registry(), shell=shell
    )
    try:
        calls = 0
        real_expected = project_bite.expected_entries

        def spy_expected(tree: project_bite.Tree) -> tuple[tuple[str, str, str, bytes], ...]:
            nonlocal calls
            calls += 1
            return real_expected(tree)

        monkeypatch.setattr(project_bite, "expected_entries", spy_expected)
        reused = project_bite.make_copy(
            root, tmp_path / "copy-1", registry=project_bite.Registry(), shell=shell
        )
        try:
            assert calls == 0
            assert reused.expected == first.expected
        finally:
            reused.close()
        stale = project_bite.make_copy(
            root, tmp_path / "copy-2", registry=project_bite.Registry(), shell=project_bite.Shell()
        )
        try:
            assert calls == 1
            assert stale.expected == first.expected
        finally:
            stale.close()
    finally:
        first.close()


def test_restore_batches_multiple_deleted_files_and_symlinks_into_one_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    write(repo, "src/one.txt", "one\n")
    write(repo, "src/two.txt", "two\n")
    root = project(repo, {"lint": LINT}, bite("lint", "a planted word"))
    (root / "src/link.txt").symlink_to("one.txt")
    commit(root, "chore: add link")
    scratch = tmp_path / "copy"
    copy = project_bite.make_copy(
        root, scratch, registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    try:
        (scratch / "src/one.txt").unlink()
        (scratch / "src/two.txt").unlink()
        (scratch / "src/link.txt").unlink()
        calls: list[tuple[str, ...]] = []
        real_git_bytes = project_bite.git_bytes

        def spy_git_bytes(target: Path | project_bite.Tree, *args: str, **kwargs: object) -> bytes:
            calls.append(args)
            return real_git_bytes(target, *args, **kwargs)  # type: ignore[arg-type]

        monkeypatch.setattr(project_bite, "git_bytes", spy_git_bytes)
        copy.restore()
        batch_calls = [args for args in calls if args[:2] == ("cat-file", "--batch")]
        assert len(batch_calls) == 2
        assert (scratch / "src/one.txt").read_text(encoding="utf-8") == "one\n"
        assert (scratch / "src/two.txt").read_text(encoding="utf-8") == "two\n"
        assert (scratch / "src/link.txt").readlink() == Path("one.txt")
    finally:
        copy.close()


def test_restore_skips_reset_and_contained_without_links_and_closes_nested_dir_on_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    write(repo, "src/nested/deep.txt", "ok\n")
    root = project(repo, {"lint": LINT}, bite("lint", "a planted word"))
    scratch = tmp_path / "copy"
    copy = project_bite.make_copy(
        root, scratch, registry=project_bite.Registry(), shell=project_bite.Shell()
    )
    try:
        calls: list[tuple[str, ...]] = []
        real_git_in = project_bite.git_in

        def spy_git_in(target: Path | project_bite.Tree, *args: str, **kwargs: object) -> str:
            calls.append(args)
            return real_git_in(target, *args, **kwargs)  # type: ignore[arg-type]

        monkeypatch.setattr(project_bite, "git_in", spy_git_in)
        copy.restore()
        assert not any(args[:1] == ("reset",) for args in calls)
        assert not any(args[:1] == ("ls-tree",) for args in calls)
        shutil.rmtree(scratch / "src/nested")
        (scratch / "src/nested").write_text("file instead of dir\n", encoding="utf-8")
        with pytest.raises(project_bite.Unprovable, match="is a file standing where a directory"):
            copy.tree.missing_expected(copy.expected)
    finally:
        copy.close()


def test_multi_lane_avoids_stealing_an_active_gates_faults_and_reuses_clean_runs(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    counter = tmp_path / "runs.log"
    gate = f'echo x >> "{counter}"; if grep -rl planted src; then echo "L001"; exit 1; fi'
    registry = (
        bite("alpha", "one", 'write = { path = "src/a1.txt", content = "planted\\n" }')
        + bite("alpha", "two", 'write = { path = "src/a2.txt", content = "planted\\n" }')
        + bite("beta", "one", 'write = { path = "src/b1.txt", content = "planted\\n" }')
        + bite("beta", "two", 'write = { path = "src/b2.txt", content = "planted\\n" }')
    )
    root = project(tmp_path / "repo", {"alpha": gate, "beta": gate}, registry)
    assert project_bite.main(["project_bite.py", "--root", str(root), "--jobs", "2"]) == 0
    assert shown(capsys).count(": bites\n") == 4
    assert len(counter.read_text(encoding="utf-8").splitlines()) <= 12
    fault = project_bite.Write("src/x.txt", "x")
    tasks = [
        (
            project_bite.Row("q", "t", "1", "just alpha"),
            [project_bite.Bite("alpha", "one", "E", fault)],
        ),
        (
            project_bite.Row("q", "t", "1", "just alpha"),
            [project_bite.Bite("alpha", "two", "E", fault)],
        ),
        (
            project_bite.Row("q", "t", "1", "just beta"),
            [project_bite.Bite("beta", "one", "E", fault)],
        ),
        (project_bite.Row("q", "t", "1", "just empty"), []),
    ]
    board = schedule.Board(range(len(tasks)), schedule.Schedule(), lambda i: tasks[i][0].gate)
    assert board.take() == 0
    assert project_bite.runs_on_other_lane(board, tasks, 1) is True
    assert project_bite.runs_on_other_lane(board, tasks, 2) is False
    assert project_bite.runs_on_other_lane(board, tasks, 3) is False
    assert board.take(avoid=functools.partial(project_bite.runs_on_other_lane, board, tasks)) == 2


def test_editing_or_adding_a_file_under_a_remove_glob_does_not_trigger_changed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    emptied = bite("tests", "empty", 'remove = ["tests/*.t"]', expect="no test")
    root = targeted(tmp_path, registry=bite("lint", WORD) + emptied + bite("slow", WORD))
    write(root, "tests/one.t", "edited\n")
    write(root, "tests/two.t", "added\n")
    targets = project_bite.fault_targets(root, "main")
    assert project_bite.targeted_by(targets, "tests/one.t", removed=False) == set()
    assert project_bite.targeted_by(targets, "tests/one.t", removed=True) == {("tests", "empty")}
    assert project_bite.gate_paths_changed(root, "main") == []
    assert project_bite.changed_gates(root) == frozenset()
    assert prove(root, "--changed") == 0
    assert "touches no path that defines a gate; nothing to prove" in shown(capsys)
    assert (
        project_bite.could_affect(root, "main", [project_bite.Touched("tests/one.t", "fault")])
        == []
    )

    (root / "tests/one.t").unlink()
    assert project_bite.deleted_paths(root, "main") == {"tests/one.t"}
    assert [t.path for t in project_bite.gate_paths_changed(root, "main") or []] == ["tests/one.t"]
    assert project_bite.changed_gates(root) == frozenset({"tests"})


def test_changed_gates_reports_targeted_pr_gates_and_empty_when_untargeted(tmp_path: Path) -> None:
    plain = tmp_path / "plain"
    plain.mkdir()
    assert project_bite.changed_gates(plain) == frozenset()

    adopted = repos.repository(tmp_path / "adopted")
    git(adopted, "checkout", "-q", "-b", "adopt")
    write(adopted, BINDING, "| lint | a tool | 0 | ok | `just lint` |\n")
    assert project_bite.changed_gates(adopted) == frozenset()

    swap = 'replace = [{ path = "src/code.txt", old = "clean", new = "planted" }]'
    root = targeted(tmp_path, registry=bite("lint", WORD, swap) + bite("tests", WORD))
    assert project_bite.changed_gates(root) == frozenset()

    write(root, "src/code.txt", "changed target\n")
    assert project_bite.changed_gates(root) == frozenset({"lint"})

    write(root, str(project_bite.REGISTRY), "not valid toml = [\n")
    assert project_bite.changed_gates(root) == frozenset()


def test_arg_paths_extracts_exact_repo_paths_and_ignores_flags_and_outside() -> None:
    found = project_bite.arg_paths(
        [
            "--only",
            "src/refusal.txt",
            "--include=./src/other.txt",
            "--empty=",
            "tests/one.t::case_name",
            "src/kernel.txt:10-20",
            ".",
            "./",
            "../outside.txt",
            "/abs/path.txt",
            "src",
        ]
    )
    assert found == {
        "src/refusal.txt",
        "src/other.txt",
        "tests/one.t",
        "src/kernel.txt",
        "src",
    }


def test_editing_a_file_named_in_bite_args_triggers_only_that_bite(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    narrow = (
        bite("tests", "narrowed", 'write = { path = "src/planted.txt", content = "planted\\n" }')
        + 'args = ["--only", "src/code.txt", "tests/one.t::case_one", "--opt=src/other.txt"]\n'
    )
    sibling = (
        bite("tests", "dir-arg", 'write = { path = "src/sibling.txt", content = "planted\\n" }')
        + 'args = ["src"]\n'
    )
    same = (
        bite("lint", "both", 'replace = [{ path = "src/other.txt", old = "ok", new = "planted" }]')
        + 'args = ["src/other.txt"]\n'
    )
    root = targeted(tmp_path, registry=narrow + sibling + same + bite("slow", WORD))
    write(root, "src/other.txt", "ok\n")
    write(root, "src/unrelated.txt", "clean\n")
    git(root, "add", "src/other.txt", "src/unrelated.txt")
    git(root, "commit", "-q", "-m", "add extra files")
    git(root, "branch", "-f", "main", "HEAD")

    write(root, "src/unrelated.txt", "edited\n")
    assert project_bite.gate_paths_changed(root, "main") == []
    assert project_bite.changed_gates(root) == frozenset()

    write(root, "src/code.txt", "edited helper\n")
    assert [t.path for t in project_bite.gate_paths_changed(root, "main") or []] == ["src/code.txt"]
    assert project_bite.changed_gates(root) == frozenset({"tests"})
    causes = project_bite.could_affect(root, "main", project_bite.gate_paths_changed(root, "main"))
    assert causes == [
        project_bite.Cause(
            "tests",
            "src/code.txt is named in the args of bite `narrowed`",
            bite="narrowed",
        )
    ]
    assert prove(root, "--changed") == 0
    out = shown(capsys)
    assert "bite: tests: src/code.txt is named in the args of bite `narrowed`" in out
    assert "bite: tests: narrowed: bites" in out
    assert "dir-arg" not in out

    git(root, "checkout", "--", "src/code.txt")
    write(root, "tests/one.t", "edited test\n")
    assert project_bite.changed_gates(root) == frozenset({"tests"})

    git(root, "checkout", "--", "tests/one.t")
    write(root, "src/other.txt", "changed\n")
    causes = project_bite.could_affect(root, "main", project_bite.gate_paths_changed(root, "main"))
    assert causes == [
        project_bite.Cause("lint", "src/other.txt is changed by bite `both`", bite="both"),
        project_bite.Cause(
            "tests",
            "src/other.txt is named in the args of bite `narrowed`",
            bite="narrowed",
        ),
    ]


def test_tail_preserves_short_output_and_plain_long_tail() -> None:
    assert project_bite.tail("") == ""
    short = [f"line {i}" for i in range(project_bite.TAIL)]
    assert project_bite.tail("\n".join(short)) == "\n".join(short)

    plain = [f"frame {i}" for i in range(project_bite.TAIL + 10)]
    assert project_bite.tail("\n".join(plain)) == "\n".join(plain[-project_bite.TAIL :])


def test_tail_surfaces_earlier_failure_hint_above_the_tail_window() -> None:
    lines = [
        "running 1 test",
        "thread 'worker' panicked at crates/support/src/lib.rs:42:9:",
        "read_dir /tmp/ratchet-bite-old/copy-0/db/migrations: No such file or directory",
        "note: run with RUST_BACKTRACE=1",
        *[f"  {i}: std::panicking::frame_{i}" for i in range(10)],
        *[f"banner {i}" for i in range(project_bite.TAIL)],
    ]
    preview = project_bite.tail("\n".join(lines)).splitlines()
    assert preview == [
        "thread 'worker' panicked at crates/support/src/lib.rs:42:9:",
        "read_dir /tmp/ratchet-bite-old/copy-0/db/migrations: No such file or directory",
        "note: run with RUST_BACKTRACE=1",
        "...",
        *[f"banner {i}" for i in range(project_bite.TAIL)],
    ]

    adjacent = [
        "setup ok",
        "error[E0425]: cannot find value `x`",
        "  --> src/lib.rs:3:5",
        *[f"tail {i}" for i in range(project_bite.TAIL)],
    ]
    assert project_bite.tail("\n".join(adjacent)).splitlines() == [
        "error[E0425]: cannot find value `x`",
        "  --> src/lib.rs:3:5",
        *[f"tail {i}" for i in range(project_bite.TAIL)],
    ]


def test_tail_does_not_duplicate_hint_already_inside_tail_window() -> None:
    lines = [
        *[f"setup {i}" for i in range(6)],
        "FAIL tests/test_mod.py::test_case",
        "AssertionError: expected 1",
        *[f"summary {i}" for i in range(project_bite.TAIL - 2)],
    ]
    assert project_bite.tail("\n".join(lines)).splitlines() == lines[-project_bite.TAIL :]


def test_red_before_and_other_reason_previews_keep_earlier_panic_lines(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    body = (
        "echo \"thread 'main' panicked at src/lib.rs:10:5:\"\n"
        'echo "missing migrations directory"\n'
        'echo "stack backtrace:"\n'
        'i=0; while [ "$i" -lt 20 ]; do echo "  frame $i"; i=$((i + 1)); done\n'
        "exit 1"
    )
    root = project(tmp_path / "repo", {"formal": body}, bite("formal", "model drift"))
    assert prove(root) == 1
    out = shown(capsys)
    assert "RED BEFORE THE FAULT" in out
    assert "thread 'main' panicked at src/lib.rs:10:5:" in out
    assert "missing migrations directory" in out
    assert "..." in out
    assert "  frame 19" in out

    planted = (
        "if grep -rl planted src >/dev/null 2>&1; then\n"
        "  echo \"thread 'main' panicked at src/model.rs:7:3:\"\n"
        '  echo "unexpected panic detail"\n'
        '  i=0; while [ "$i" -lt 20 ]; do echo "  bt $i"; i=$((i + 1)); done\n'
        "  exit 1\n"
        "fi"
    )
    other = project(tmp_path / "other", {"formal": planted}, bite("formal", "model drift"))
    assert prove(other) == 1
    out_other = shown(capsys)
    assert "RED FOR ANOTHER REASON" in out_other
    assert "thread 'main' panicked at src/model.rs:7:3:" in out_other
    assert "unexpected panic detail" in out_other
    assert "..." in out_other
    assert "  bt 19" in out_other


def test_dirty_working_tree_additions_become_scratch_base_for_relative_bites(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    gate_body = (
        "head_cnt=$(ls tests/*.txt 2>/dev/null | wc -l)\n"
        "base_cnt=$(git ls-tree -r --name-only origin/main -- tests | grep -c '\\.txt$' || true)\n"
        'if [ "$head_cnt" -lt "$base_cnt" ]; then echo "below base count"; exit 1; fi'
    )
    bite_toml = (
        "[[bite]]\n"
        'gate = "test-counts"\n'
        'name = "deleted test file lowers count"\n'
        'expect = "below base count"\n'
        'remove = ["tests/a.txt"]\n'
    )
    root = project(tmp_path / "repo", {"test-counts": gate_body}, bite_toml)
    (root / "tests").mkdir(exist_ok=True)
    (root / "tests/a.txt").write_text("a\n", encoding="utf-8")
    commit(root, "add initial test file")
    git(root, "update-ref", "refs/remotes/origin/main", git(root, "rev-parse", "HEAD"))
    (root / "tests/b.txt").write_text("b\n", encoding="utf-8")
    (root / "tests/c.txt").write_text("c\n", encoding="utf-8")
    assert prove(root) == 0
    assert "test-counts: deleted test file lowers count: bites" in shown(capsys)


def test_diagnostic_matched_bites_reject_crashes_and_support_regex_list_and_forbid(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    crash_bite = project_bite.Bite("lint", "crash", "L001", project_bite.Write("src/a.txt", "x\n"))
    crash_out = project_bite.judge(
        crash_bite,
        "",
        project_bite.Run(1, "SyntaxError: invalid syntax\nL001\n"),
    )
    assert crash_out.verdict is project_bite.Verdict.FALSE_BITE
    assert "FALSE BITE: accidental crash matched 'SyntaxError'" in crash_out.detail

    allowed_crash = project_bite.Bite(
        "lint",
        "syntax",
        "SyntaxError",
        project_bite.Write("src/a.txt", "x\n"),
        allow_crash=True,
    )
    assert (
        project_bite.judge(
            allowed_crash, "", project_bite.Run(1, "SyntaxError: bad syntax\n")
        ).verdict
        is project_bite.Verdict.BITES
    )

    forbid_literal = project_bite.Bite(
        "lint",
        "forbid",
        "L001",
        project_bite.Write("src/a.txt", "x\n"),
        forbid=("panic:",),
        allow_crash=True,
    )
    forbid_out = project_bite.judge(forbid_literal, "", project_bite.Run(1, "panic: boom\nL001\n"))
    assert forbid_out.verdict is project_bite.Verdict.FALSE_BITE
    assert "FALSE BITE: forbidden output matched 'panic:'" in forbid_out.detail

    forbid_regex = project_bite.Bite(
        "lint",
        "forbid-re",
        "L001",
        project_bite.Write("src/a.txt", "x\n"),
        forbid=("[unclosed", r"ERR-\d{3}"),
    )
    assert (
        project_bite.judge(forbid_regex, "", project_bite.Run(1, "ERR-500\nL001\n")).verdict
        is project_bite.Verdict.FALSE_BITE
    )
    assert (
        project_bite.judge(forbid_regex, "", project_bite.Run(1, "L001\n")).verdict
        is project_bite.Verdict.BITES
    )

    multi_expect = project_bite.Bite(
        "lint",
        "multi",
        (r"E\d{3}", "src/_bite.txt"),
        project_bite.Write("src/_bite.txt", "x\n"),
    )
    assert (
        project_bite.judge(multi_expect, "", project_bite.Run(1, "E404 in src/_bite.txt\n")).verdict
        is project_bite.Verdict.BITES
    )
    missing_second = project_bite.judge(multi_expect, "", project_bite.Run(1, "E404 only\n"))
    assert missing_second.verdict is project_bite.Verdict.OTHER_REASON
    assert "src/_bite.txt" in missing_second.detail

    bad_regex_expect = project_bite.Bite(
        "lint", "bad-re", "[unclosed", project_bite.Write("src/a.txt", "x\n")
    )
    assert (
        project_bite.judge(bad_regex_expect, "", project_bite.Run(1, "different\n")).verdict
        is project_bite.Verdict.OTHER_REASON
    )

    parsed, problems = project_bite.read_registry(
        '[[bite]]\ngate = "lint"\nname = "list"\n'
        'write = { path = "src/a.txt", content = "x" }\n'
        'expect = ["E\\\\d+", "src/a.txt"]\n'
        'forbid = ["TimeoutError"]\n'
        "allow_crash = true\n"
    )
    assert problems == []
    assert parsed.bites[0].expect == (r"E\d+", "src/a.txt")
    assert parsed.bites[0].forbid == ("TimeoutError",)
    assert parsed.bites[0].allow_crash is True

    header = '[[bite]]\ngate = "lint"\nname = "x"\nwrite = { path = "src/a.txt", content = "x" }\n'
    for bad_toml, needle in (
        (header + "expect = []\n", "'expect' is a non-empty string"),
        (header + "expect = 123\n", "'expect' is a non-empty string"),
        (header + 'expect = "L001"\nforbid = "bad"\n', "'forbid' is a list of non-empty strings"),
        (header + 'expect = "L001"\nallow_crash = "yes"\n', "'allow_crash' is true or false"),
    ):
        _, errs = project_bite.read_registry(bad_toml)
        assert len(errs) == 1
        assert needle in errs[0]

    legacy_toml = (
        '[[bite]]\ngate = "lint"\nname = "legacy"\n'
        'write = { path = "src/_bite.txt", content = "planted\\n" }\n'
    )
    root = project(tmp_path / "legacy", {"lint": LINT}, legacy_toml)
    assert prove(root) == 1
    assert "has no 'expect' diagnostic pattern" in shown(capsys)
    owed_text = (
        '[[owed]]\nrule = "bites"\npath = "quality/bites.toml"\n'
        "problem = \"bite 'legacy' of gate 'lint' has no 'expect' diagnostic pattern\"\n"
        'since = "0.28.0"\n'
    )
    write(root, "quality/owed.toml", owed_text)
    commit(root, "chore: record legacy bite missing expect as owed")
    assert prove(root) == 0
    assert "bite: lint: legacy: bites" in shown(capsys)
