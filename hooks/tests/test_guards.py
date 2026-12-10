from __future__ import annotations

import pytest

from ratchet_guards import hook, records
from ratchet_guards.manifest import GROUND_TRUTH_GROUP, TEST_CONTRACTS_GROUP, parse
from tests.support import ROOT, FakeFilesystem, FakeRepo, make_guard


def _edit(old: str, new: str) -> dict[str, str]:
    return {"old_string": old, "new_string": new}


def _ground_truth_guard(group_name: str = TEST_CONTRACTS_GROUP) -> hook.Guard:
    manifest = parse(
        f'[[group]]\nname = "{group_name}"\n'
        'reason = "Ground-truth fixtures are immutable once committed."\n'
        'edit = "append"\n'
        'paths = ["tests/ground-truth/**"]\n'
    )
    existing = "/repo/tests/ground-truth/v1.json"
    nested = "/repo/tests/ground-truth/nested/golden.json"
    filesystem = FakeFilesystem(
        manifest=manifest,
        contents={existing: '{"v": 1}\n', nested: '{"golden": true}\n'},
        merged={
            "tests/ground-truth/v1.json": '{"v": 1}\n',
            "tests/ground-truth/nested/golden.json": '{"golden": true}\n',
        },
    )
    return make_guard(FakeRepo(branch="feat/work"), manifest=manifest, filesystem=filesystem)


@pytest.mark.parametrize("group_name", [TEST_CONTRACTS_GROUP, GROUND_TRUTH_GROUP])
def test_ground_truth_pretooluse_blocks_edit_append_overwrite_patch_and_shell(
    group_name: str,
) -> None:
    guard = _ground_truth_guard(group_name)

    assert (
        hook.decide(
            {
                "tool_name": "Write",
                "tool_input": {
                    "file_path": "tests/ground-truth/brand_new.json",
                    "content": '{"v": 2}\n',
                },
                "cwd": str(ROOT),
            },
            guard,
        )
        is None
    )

    blocked_calls = [
        (
            "Edit",
            {
                "file_path": "tests/ground-truth/v1.json",
                **_edit('{"v": 1}\n', '{"v": 1}\n{"v": 2}\n'),
            },
            "guard-path-locked",
        ),
        (
            "Write",
            {"file_path": "tests/ground-truth/v1.json", "content": '{"v": 9}\n'},
            "guard-path-locked",
        ),
        (
            "Write",
            {
                "file_path": "tests/ground-truth/v1.json",
                "content": '{"extra": 1}\n',
                "append": True,
            },
            "guard-path-locked",
        ),
        (
            "MultiEdit",
            {
                "file_path": "tests/ground-truth/nested/golden.json",
                "edits": [_edit('{"golden": true}\n', '{"golden": true}\n{"more": 1}\n')],
            },
            "guard-path-locked",
        ),
        (
            "apply_patch",
            {
                "input": (
                    "*** Begin Patch\n"
                    "*** Update File: tests/ground-truth/v1.json\n"
                    "@@\n"
                    ' {"v": 1}\n'
                    '+{"v": 2}\n'
                    "*** End Patch"
                )
            },
            "guard-path-locked",
        ),
        (
            "apply_patch",
            {
                "input": (
                    "*** Begin Patch\n*** Delete File: tests/ground-truth/v1.json\n*** End Patch"
                )
            },
            "guard-path-locked",
        ),
        (
            "apply_patch",
            {
                "input": (
                    "*** Begin Patch\n"
                    "*** Update File: tests/ground-truth/v1.json\n"
                    "*** Move to: tests/ground-truth/moved.json\n"
                    "@@\n"
                    ' {"v": 1}\n'
                    "*** End Patch"
                )
            },
            "guard-path-locked",
        ),
        ("Bash", {"command": "rm tests/ground-truth/v1.json"}, "guard-path-write"),
        ("Bash", {"command": "echo '{}' >> tests/ground-truth/v1.json"}, "guard-path-write"),
        ("Bash", {"command": "echo '{}' > tests/ground-truth/v1.json"}, "guard-path-write"),
        (
            "Bash",
            {"command": "sed -i 's/1/2/' tests/ground-truth/v1.json"},
            "guard-path-write",
        ),
        (
            "Bash",
            {"command": "mv tests/ground-truth/v1.json tests/ground-truth/v2.json"},
            "guard-path-write",
        ),
    ]

    for tool_name, tool_input, expected_rule in blocked_calls:
        verdict = hook.decide(
            {"tool_name": tool_name, "tool_input": tool_input, "cwd": str(ROOT)},
            guard,
        )
        assert verdict is not None, (group_name, tool_name, tool_input)
        assert verdict.rule == expected_rule, (group_name, tool_name, verdict)
        if (
            expected_rule == "guard-path-locked"
            and "Delete File" not in str(tool_input)
            and "Move to" not in str(tool_input)
        ):
            assert "ground-truth fixtures are immutable once committed" in verdict.detail


def test_ground_truth_records_rejects_any_mutation_or_deletion() -> None:
    before = records.Before('{"v": 1}\n')
    with pytest.raises(
        records.NotAdditiveError, match="ground-truth fixtures are immutable once committed"
    ):
        records.additions("tests/ground-truth/sub/v1.json", before, '{"v": 1}\n')
    assert (
        records.note("tests/ground-truth/sub/v1.json", before, None)
        == "not additive: it is deleted"
    )
    assert records.additions(
        "tests/ground-truth/sub/new.json", records.Before(None), '{"v": 1}\n'
    ) == ["ground-truth fixture tests/ground-truth/sub/new.json"]
