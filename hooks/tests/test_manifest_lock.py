import io
import json
from pathlib import Path

import pytest

from ratchet_guards import hook
from tests.support import PLUGIN_ROOT
from tests.test_hook import _git, checkout, switch_to_a_branch

TEMPLATE = (PLUGIN_ROOT / "skills/adopt/templates/guards/manifest.toml").read_text(encoding="utf-8")
MANIFEST = "guards/manifest.toml"
GONE = (
    "guards/manifest.toml is gone from the default branch, which held it, so every guard path it "
    "named is locked until the owner puts it back."
)
COMMITTED = "Guard paths come from guards/manifest.toml"
EXTRA_GROUP = '\n[[group]]\nname = "extra"\nreason = "More guard paths."\npaths = ["extra/**"]\n'
EXTRA_DOOR = '\n[[door]]\nname = "schema"\nreason = "A schema ships once."\npaths = ["db/**"]\n'


def unbound(name: str) -> str:
    start = TEMPLATE.index(f'name = "{name}"\n')
    return TEMPLATE[start : TEMPLATE.index("paths = []\n", start) + len("paths = []\n")]


def bound(name: str, pattern: str) -> str:
    table = unbound(name)
    return TEMPLATE.replace(table, table.replace("paths = []", f"paths = [\n    {pattern},\n]"))


def answer(root: Path, tool: str, **tool_input: str) -> dict[str, str]:
    case = {"tool_name": tool, "tool_input": tool_input, "cwd": str(root)}
    stdout = io.StringIO()
    assert hook.main(root, io.StringIO(json.dumps(case)), stdout, project=root) == 0
    return json.loads(stdout.getvalue())["hookSpecificOutput"] if stdout.getvalue() else {}


def write(root: Path, path: str, content: str = "x\n") -> dict[str, str]:
    return answer(root, "Write", file_path=str(root / path), content=content)


def shell(root: Path, command: str) -> dict[str, str]:
    return answer(root, "Bash", command=command)


def commit_all(root: Path, subject: str) -> None:
    _git(root, "add", "-A")
    _git(root, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", subject)


@pytest.fixture
def adopted(tmp_path: Path) -> Path:
    root = checkout(tmp_path, manifest=TEMPLATE)
    switch_to_a_branch(root)
    return root


@pytest.fixture
def vanished(tmp_path: Path) -> Path:
    root = checkout(tmp_path, manifest=TEMPLATE)
    (root / MANIFEST).write_text(TEMPLATE + EXTRA_GROUP, encoding="utf-8")
    commit_all(root, "more guard paths")
    _git(root, "rm", "-q", MANIFEST)
    commit_all(root, "no manifest")
    switch_to_a_branch(root)
    return root


@pytest.mark.parametrize("path", ["justfile", ".github/workflows/ci.yml", "extra/x", "guards/x"])
def test_a_manifest_gone_from_the_default_branch_locks_every_path_it_named(
    vanished: Path, path: str
) -> None:
    said = write(vanished, path)
    assert said["permissionDecision"] == "deny"
    assert f": {path} is in guard group" in said["permissionDecisionReason"]
    assert GONE in said["permissionDecisionReason"]
    assert COMMITTED not in said["permissionDecisionReason"]


def test_a_manifest_gone_from_the_default_branch_locks_its_paths_from_the_shell(
    vanished: Path,
) -> None:
    said = shell(vanished, "cp README.md justfile")
    assert said["permissionDecision"] == "deny"
    assert f"justfile (gate-commands). {GONE}" in said["permissionDecisionReason"]
    assert write(vanished, "src/app.py") == {}


def test_a_default_branch_that_never_held_a_manifest_is_not_adopted_yet(tmp_path: Path) -> None:
    root = checkout(tmp_path, manifest=False)
    switch_to_a_branch(root)
    (root / "guards").mkdir()
    (root / MANIFEST).write_text(TEMPLATE, encoding="utf-8")
    commit_all(root, "the adoption, on its branch")
    for path in ("justfile", ".claude/settings.json", ".github/workflows/ci.yml", "AGENTS.md"):
        assert write(root, path) == {}
    assert write(root, MANIFEST, TEMPLATE + EXTRA_GROUP) == {}
    assert shell(root, f"git rm -q {MANIFEST}") == {}


@pytest.mark.parametrize(
    "command",
    [
        f"git rm -q {MANIFEST}",
        f"rm {MANIFEST}",
        f"rm -r {Path(MANIFEST).parent}",
        f"mv {MANIFEST} guards/old.toml",
        f"git mv {MANIFEST} guards/old.toml",
        f"printf '' > {MANIFEST}",
        f"cat extra.toml >> {MANIFEST}",
    ],
)
def test_the_manifest_cannot_be_deleted_renamed_or_written_from_the_shell_on_a_branch(
    adopted: Path, command: str
) -> None:
    said = shell(adopted, command)
    assert said["permissionDecision"] == "deny"
    assert "(manifest-file)" in said["permissionDecisionReason"]
    assert COMMITTED not in said["permissionDecisionReason"]


def test_a_patch_cannot_delete_or_change_the_manifest_on_a_branch(adopted: Path) -> None:
    for verb in ("Delete File", "Update File"):
        patch = f"*** Begin Patch\n*** {verb}: {MANIFEST}\n*** End Patch\n"
        said = answer(adopted, "apply_patch", input=patch)
        assert said["permissionDecision"] == "deny"
    add_group = (
        f"*** Begin Patch\n*** Update File: {MANIFEST}\n@@\n"
        ' on = "removal"\n paths = []\n+\n+[[group]]\n+name = "extra"\n'
        '+reason = "More guard paths."\n+paths = ["extra/**"]\n*** End Patch\n'
    )
    assert answer(adopted, "apply_patch", input=add_group) == {}
    remove_path = (
        f"*** Begin Patch\n*** Update File: {MANIFEST}\n@@\n"
        ' paths = [\n-    "justfile",\n     "scripts/**",*** End Patch\n'
    )
    assert answer(adopted, "apply_patch", input=remove_path)["permissionDecision"] == "deny"


def test_antigravity_edit_file_edits_list_adds_to_manifest_on_a_branch(adopted: Path) -> None:
    tool_call = {
        "toolCall": {
            "name": "edit_file",
            "args": {
                "Path": str(adopted / MANIFEST),
                "Edits": [
                    {
                        "Target": unbound("fitness"),
                        "Replacement": unbound("fitness").replace(
                            "paths = []", 'paths = ["tests/fitness/**"]'
                        ),
                    },
                    {
                        "Target": unbound("one-way"),
                        "Replacement": unbound("one-way").replace(
                            "paths = []", 'paths = ["db/migrations/**"]'
                        ),
                    },
                ],
            },
        },
        "cwd": str(adopted),
    }
    stdout = io.StringIO()
    assert hook.main(adopted, io.StringIO(json.dumps(tool_call)), stdout, project=adopted) == 0
    assert json.loads(stdout.getvalue()) == {"decision": "ask"}


@pytest.mark.parametrize(
    ("written", "why"),
    [
        ("", "does not parse"),
        (TEMPLATE.replace('    "justfile",\n', ""), "changes, removes or reorders a [[group]]"),
        (
            TEMPLATE.replace('    "justfile",\n', '    "x/**",\n    "justfile",\n', 1),
            "changes, removes or reorders a [[group]]",
        ),
        (
            TEMPLATE.replace('"quality/**",\n', '"quality/**",\n]\nexclude = [\n    "x",\n'),
            "changes, removes or reorders a [[group]]",
        ),
        (TEMPLATE.replace('on = "rewrite"\n', ""), "changes, removes or reorders a [[door]]"),
        (EXTRA_GROUP + TEMPLATE, "changes, removes or reorders a [[group]]"),
        (
            bound("tool-config", '".claude/settings.json"'),
            "'.claude/settings.json' in [[group]] 'tool-config' also matches paths of 'harness'",
        ),
        (
            bound("tool-config", '".c*/**"'),
            "'.c*/**' in [[group]] 'tool-config' also matches paths of 'harness'",
        ),
    ],
)
def test_a_write_that_does_more_than_add_to_the_manifest_is_denied_on_a_branch(
    adopted: Path, written: str, why: str
) -> None:
    said = write(adopted, MANIFEST, written)
    assert said["permissionDecision"] == "deny"
    assert "This edit is not an addition" in said["permissionDecisionReason"]
    assert why in said["permissionDecisionReason"]


def test_an_edit_the_guard_cannot_apply_to_the_manifest_is_denied(adopted: Path) -> None:
    said = answer(
        adopted,
        "Edit",
        file_path=str(adopted / MANIFEST),
        old_string="no such text",
        new_string=EXTRA_GROUP,
    )
    assert said["permissionDecision"] == "deny"
    assert (
        "the guard cannot tell what this Edit call would write" in said["permissionDecisionReason"]
    )


def test_a_write_or_edit_that_appends_whole_groups_or_doors_passes_on_a_branch(
    adopted: Path,
) -> None:
    assert write(adopted, MANIFEST, TEMPLATE + EXTRA_GROUP + EXTRA_DOOR) == {}
    assert write(adopted, MANIFEST, "# the owner's words\n" + TEMPLATE + EXTRA_GROUP) == {}
    last = 'on = "removal"\npaths = []\n'
    edit = answer(
        adopted,
        "Edit",
        file_path=str(adopted / MANIFEST),
        old_string=last,
        new_string=last + EXTRA_GROUP,
    )
    assert edit == {}
    assert write(adopted, "guards/notes.md") == {}


def test_an_addition_is_read_against_the_default_branchs_manifest_not_the_work_tree(
    adopted: Path,
) -> None:
    shrunk = TEMPLATE.replace('    "justfile",\n', "")
    (adopted / MANIFEST).write_text(shrunk, encoding="utf-8")
    said = write(adopted, MANIFEST, shrunk + EXTRA_GROUP)
    assert said["permissionDecision"] == "deny"
    assert "changes, removes or reorders a [[group]]" in said["permissionDecisionReason"]


@pytest.mark.parametrize(
    ("name", "pattern"),
    [
        ("tool-config", '"eslint.config.js"'),
        ("fitness", '"tests/fitness/**"'),
        ("one-way", '"db/migrations/**"'),
    ],
)
def test_an_edit_that_adds_a_path_to_a_group_or_door_passes_on_a_branch(
    adopted: Path, name: str, pattern: str
) -> None:
    table = unbound(name)
    edit = answer(
        adopted,
        "Edit",
        file_path=str(adopted / MANIFEST),
        old_string=table,
        new_string=table.replace("paths = []", f"paths = [{pattern}]"),
    )
    assert edit == {}


def test_an_addition_to_the_manifest_on_the_default_branch_is_made_on_a_branch(
    tmp_path: Path,
) -> None:
    root = checkout(tmp_path, manifest=TEMPLATE)
    said = write(root, MANIFEST, TEMPLATE + EXTRA_GROUP)
    assert said["permissionDecision"] == "deny"
    assert "Make the change on a branch" in said["permissionDecisionReason"]


def test_a_manifest_that_locks_itself_takes_no_addition_either(tmp_path: Path) -> None:
    locked = TEMPLATE.replace('name = "manifest"\n', 'name = "manifest"\nedit = "deny"\n')
    root = checkout(tmp_path, manifest=locked)
    switch_to_a_branch(root)
    said = write(root, MANIFEST, locked + EXTRA_GROUP)
    assert said["permissionDecision"] == "deny"
    assert f"{MANIFEST} is in guard group 'manifest'" in said["permissionDecisionReason"]
