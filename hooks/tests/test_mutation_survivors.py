import hashlib
import io
import json
from pathlib import Path

import pytest

import mutation_survivors as gate
from tests.repos import branch, commit, repository, write

Out = pytest.CaptureFixture[str]

CARGO = Path(__file__).parent / "fixtures/cargo-mutants"
RUST = "src/lib.rs"
UNTESTED_MINUS = "src/lib.rs:BinaryOperator:-@2:11-2:12"

SOURCE_TEXT = (
    "import x from 'y';\n\nexport function add(a, b) {\n  return a + b;\n}\n\n"
    "export const mul = (a, b) => {\n  return a * b;\n};\n"
)


def register(root: Path, *entries: str) -> None:
    write(root, str(gate.REGISTER), "# register\n\n" + "\n\n".join(entries) + "\n")


def entry(tool: str, identity: str, function_hash: str, **overrides: str) -> str:
    fields = {
        "tool": json.dumps(tool),
        "identity": json.dumps(identity),
        "function_hash": json.dumps(function_hash),
        "reason": '"Equivalent: the operands commute in every call site."',
        "date": "2026-11-07",
    }
    fields.update(overrides)
    return "[[survivor]]\n" + "\n".join(f"{k} = {v}" for k, v in fields.items())


def run(root: Path, *flags: str) -> int:
    return gate.main(["gate", "--root", str(root), *flags])


def twin_report(
    root: Path, places: list[tuple[int, int, str]], *, header: str = "", path: str = "src/a.src"
) -> list[gate.Mutant]:
    moved = header.count("\n")
    lines = [
        json.dumps(
            {
                "file": path,
                "mutator": "ConditionalExpression",
                "replacement": "true",
                "status": status,
                "start": [line + moved, column],
                "end": [line + moved, column + 5],
            }
        )
        for line, column, status in places
    ]
    write(root, path, header + SOURCE_TEXT)
    text = "\n".join(lines) + "\n"
    write(root, "mutants.jsonl", text)
    return gate.neutral_mutants(text, root)[0]


def any_tool(root: Path, *flags: str) -> int:
    return run(root, "--tool", "any-tool", "--mutants", "mutants.jsonl", *flags)


def test_malformed_register_entries_are_named(tmp_path: Path) -> None:
    register(
        tmp_path,
        entry("any-tool", "a.src:op:-@1:1-1:2", "sha256:1"),
        entry("any-tool", "a.src:op:+@1:1-1:2", "sha256:1", reason='"short"'),
        entry("other-tool", "a", "md5:1", date='"2026-11-07"'),
        '[[survivor]]\ntool = "any-tool"',
    )
    found, problems = gate.entries(tmp_path)
    assert [e.identity for e in found] == ["a.src:op:-@1:1-1:2"]
    assert problems == [
        "quality/mutation-register.toml: survivor 2: `reason` shorter than 20 characters",
        (
            "quality/mutation-register.toml: survivor 3: "
            "`function_hash` does not start with `sha256:`; `date` missing or not a TOML date"
        ),
        (
            "quality/mutation-register.toml: survivor 4: `identity` missing; "
            "`function_hash` missing; `reason` missing; `date` missing or not a TOML date"
        ),
    ]
    write(tmp_path, str(gate.REGISTER), 'survivor = "not a list"\n')
    assert gate.entries(tmp_path) == ([], [])
    write(tmp_path, str(gate.REGISTER), "survivor = [1]\n")
    assert gate.entries(tmp_path) == (
        [],
        ["quality/mutation-register.toml: survivor 1: not a table"],
    )
    assert gate.entries(tmp_path / "elsewhere") == ([], [])


def test_unit_hash_covers_the_enclosing_top_level_declaration() -> None:
    lines = SOURCE_TEXT.splitlines()
    add = gate.unit_hash(lines, 4)
    assert add == gate.unit_hash(lines, 3) == gate.unit_hash(lines, 5)
    assert add != gate.unit_hash(lines, 8)
    assert (
        add
        == "sha256:"
        + hashlib.sha256(b"export function add(a, b) {\n  return a + b;\n}").hexdigest()
    )
    assert gate.unit_hash(lines, 1) == gate.unit_hash(lines, 2), (
        "a blank line belongs to the unit above"
    )
    assert gate.unit_hash(lines, 99) == gate.unit_hash(lines, 9), "past the end is the last unit"
    assert gate.unit_hash([], 1) == "unknown"
    assert gate.unit_bounds(lines, 4) == (2, 5)
    assert gate.unit_bounds(lines, 8) == (6, 9)
    assert gate.unit_bounds([], 1) == (0, 0)
    assert gate.unit_hash(["// comment", "x"], 2) != gate.unit_hash(["// comment"], 1)


def test_an_unregistered_survivor_names_all_three_answers(tmp_path: Path, capsys: Out) -> None:
    [survived] = twin_report(tmp_path, [(4, 12, "survived")])
    assert any_tool(tmp_path) == 1
    [line] = [x for x in capsys.readouterr().out.splitlines() if x.startswith(survived.identity)]
    for answer in ("kill it with a test", "delete that code", "equivalent, register it"):
        assert answer in line, f"the survivor's problem must offer `{answer}`: {line}"


def test_the_gate_judges_the_records_of_a_run(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    places = [(8, 11, "killed"), (4, 12, "survived"), (8, 13, "uncovered"), (4, 14, "timeout")]
    mutants = twin_report(root, [*places, (8, 15, "skipped")])
    assert any_tool(root) == 1
    out = capsys.readouterr().out
    by_status = {m.status: m for m in mutants}
    survived, uncovered = by_status["survived"], by_status["uncovered"]
    assert survived.identity == "src/a.src:ConditionalExpression:true@2:12-2:17"
    assert uncovered.identity == "src/a.src:ConditionalExpression:true@2:13-2:18"
    assert f"{survived.identity}: survived and not in quality/mutation-register.toml" in out
    assert f"{uncovered.identity}: uncovered and not in" in out
    assert "any-tool: 2/5 killed, 2 live, 0 registered in scope" in out
    register(
        root,
        entry("any-tool", survived.identity, survived.function_hash),
        entry("any-tool", uncovered.identity, uncovered.function_hash),
        entry("any-tool", "src/other.src:X:y@1:1-1:2", "sha256:0"),
    )
    assert any_tool(root) == 0, "an entry for a file outside the run is not judged"
    twin_report(root, [(8, 11, "killed"), (8, 13, "uncovered"), (4, 14, "undecided")])
    assert any_tool(root) == 1
    out = capsys.readouterr().out
    assert f"{survived.identity}: register entry is stale" in out
    assert "ConditionalExpression:true@2:14-2:19: undecided; the run did not decide it" in out


def test_two_survivors_of_one_mutator_in_one_unit_need_two_entries(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    first, second = twin_report(root, [(4, 10, "survived"), (4, 22, "survived")])
    assert first.function_hash == second.function_hash
    assert first.identity != second.identity, "where it sits in the unit is part of the identity"
    register(root, entry("any-tool", first.identity, first.function_hash))
    assert any_tool(root) == 1
    out = capsys.readouterr().out
    assert f"{second.identity}: survived and not in quality/mutation-register.toml" in out
    assert f"{first.identity}: survived" not in out
    assert "any-tool: 0/2 killed, 2 live, 1 registered in scope" in out
    register(
        root,
        entry("any-tool", first.identity, first.function_hash),
        entry("any-tool", second.identity, second.function_hash),
    )
    assert any_tool(root) == 0
    third = twin_report(root, [(4, 10, "survived"), (4, 22, "survived"), (4, 30, "survived")])[2]
    assert any_tool(root) == 1
    assert f"{third.identity}: survived and not in" in capsys.readouterr().out


def test_a_survivor_keeps_its_identity_when_the_code_above_its_unit_changes(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    (before,) = twin_report(root, [(4, 10, "survived")])
    register(root, entry("any-tool", before.identity, before.function_hash))
    assert any_tool(root) == 0
    (after,) = twin_report(root, [(4, 10, "survived")], header="// one\n// two\n// three\n")
    assert (after.identity, after.function_hash) == (before.identity, before.function_hash)
    assert any_tool(root) == 0, "an edit above the function is not a change to it"
    assert "mutation: green" in capsys.readouterr().out


def test_an_entry_without_a_position_is_red_and_says_how_to_migrate(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    first, second = twin_report(root, [(4, 10, "survived"), (4, 22, "survived")])
    old = "src/a.src:ConditionalExpression:true"
    assert first.identity.startswith(f"{old}@")
    register(root, entry("any-tool", old, first.function_hash))
    assert any_tool(root) == 1
    out = capsys.readouterr().out
    assert f"{old}: register entry has the old identity, without a position" in out
    assert f"matched {first.identity}, {second.identity}" in out
    assert f"{first.identity}: survived and not in" in out
    assert f"{second.identity}: survived and not in" in out
    register(root, entry("any-tool", old, "sha256:gone"))
    assert any_tool(root) == 1
    assert "matched nothing live" in capsys.readouterr().out


def test_a_registered_survivor_that_times_out_is_undecided_not_stale(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    (survivor,) = twin_report(root, [(4, 10, "survived")])
    register(root, entry("any-tool", survivor.identity, survivor.function_hash))
    twin_report(root, [(4, 10, "timeout")])
    assert any_tool(root) == 1
    out = capsys.readouterr().out
    assert f"{survivor.identity}: timeout; the run could not tell it from a survivor" in out
    assert "rerun it with less load" in out
    assert "stale" not in out
    register(root)
    assert any_tool(root) == 0, "a timeout nobody registered is a kill"


def test_entries_match_survivors_one_to_one(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    twin_report(root, [(4, 10, "survived"), (4, 10, "survived")])
    (first, _) = gate.neutral_mutants((root / "mutants.jsonl").read_text(), root)[0]
    register(root, entry("any-tool", first.identity, first.function_hash))
    assert any_tool(root) == 1, "two mutants at one place, one entry"
    assert f"{first.identity}: survived and not in" in capsys.readouterr().out
    register(
        root,
        entry("any-tool", first.identity, first.function_hash),
        entry("any-tool", first.identity, first.function_hash),
    )
    assert any_tool(root) == 0
    twin_report(root, [(4, 10, "survived")])
    assert any_tool(root) == 1, "an entry listed twice"
    assert f"{first.identity}: register entry is stale" in capsys.readouterr().out


def test_changed_scope_without_history_lists_the_tree(tmp_path: Path, capsys: Out) -> None:
    root = repository(tmp_path, {"src/a.src": "x", "b.txt": "y"})
    assert run(root, "--tool", "any-tool", "--changed") == 0
    assert capsys.readouterr().out == "b.txt\nsrc/a.src\n"


def cargo_records(*, shift: int = 0, units: bool = True) -> str:
    moved = []
    for line in (CARGO / "mutants.jsonl").read_text(encoding="utf-8").splitlines():
        record = json.loads(line)
        for key in ("start", "end"):
            record[key][0] += shift
        record["unit"] = [row + shift for row in record["unit"]]
        if not units:
            del record["unit"]
        moved.append(json.dumps(record))
    return "\n".join(moved) + "\n"


def crate(root: Path, *, header: str = "", records: str | None = None) -> list[gate.Mutant]:
    source = (CARGO / "lib.rs").read_text(encoding="utf-8")
    write(root, RUST, header + source)
    text = cargo_records(shift=header.count("\n")) if records is None else records
    write(root, "mutants.jsonl", text)
    return gate.neutral_mutants(text, root)[0]


def cargo(root: Path, *flags: str) -> int:
    return run(root, "--tool", "cargo-mutants", "--mutants", "mutants.jsonl", *flags)


def record(**fields: object) -> str:
    whole: dict[str, object] = {
        "file": RUST,
        "mutator": "BinaryOperator",
        "replacement": "-",
        "status": "survived",
        "start": [18, 11],
        "end": [18, 12],
    }
    return json.dumps({k: v for k, v in (whole | fields).items() if v is not None})


def test_a_real_tools_records_feed_the_gate(tmp_path: Path, capsys: Out) -> None:
    mutants = crate(tmp_path)
    assert cargo(tmp_path) == 1
    out = capsys.readouterr().out
    assert "cargo-mutants: 11/19 killed, 8 live, 0 registered in scope" in out
    assert f"{UNTESTED_MINUS}: survived and not in quality/mutation-register.toml" in out
    assert 'tool = "cargo-mutants"' in out
    live = [m for m in mutants if m.state == "survived"]
    assert len({m.identity for m in live}) == len(live), "no two survivors share an identity"
    register(tmp_path, *(entry("cargo-mutants", m.identity, m.function_hash) for m in live))
    assert cargo(tmp_path) == 0
    assert "8 live, 8 registered in scope" in capsys.readouterr().out


def test_a_real_tools_records_keep_no_text_that_names_the_machine_they_ran_on() -> None:
    lines = (CARGO / "mutants.jsonl").read_text(encoding="utf-8").splitlines()
    records = [json.loads(line) for line in lines]
    neutral = {"file", "mutator", "replacement", "status", "start", "end", "unit"}
    assert {key for record in records for key in record} <= neutral
    assert {record["file"] for record in records} == {RUST}


def test_a_survivor_of_any_tool_keeps_its_identity_when_code_above_its_unit_changes(
    tmp_path: Path, capsys: Out
) -> None:
    before = crate(tmp_path)
    register(
        tmp_path,
        *(
            entry("cargo-mutants", m.identity, m.function_hash)
            for m in before
            if m.state in gate.LIVE
        ),
    )
    assert crate(tmp_path, header="// one\n// two\n") == before
    assert cargo(tmp_path) == 0
    source = (tmp_path / RUST).read_text(encoding="utf-8")
    write(tmp_path, RUST, source.replace("value + 1", "1 + value"))
    assert cargo(tmp_path) == 1
    out = capsys.readouterr().out
    assert f"{UNTESTED_MINUS}: survived and not in" in out, "the unit changed, so its hash did"
    assert f"{UNTESTED_MINUS}: register entry is stale" in out


def test_without_a_unit_the_enclosing_top_level_declaration_is_the_unit(tmp_path: Path) -> None:
    with_units = crate(tmp_path)
    assert crate(tmp_path, records=cargo_records(units=False)) == with_units


def test_the_states_of_the_input_are_judged(tmp_path: Path, capsys: Out) -> None:
    states = ["killed", "uncovered", "timeout", "undecided", "skipped"]
    text = "\n\n".join(record(status=state, start=[18, 5 + n]) for n, state in enumerate(states))
    (timed_out,) = [m for m in crate(tmp_path, records=text) if m.state == "timeout"]
    register(tmp_path, entry("cargo-mutants", timed_out.identity, timed_out.function_hash))
    assert cargo(tmp_path) == 1
    out = capsys.readouterr().out
    assert "cargo-mutants: 2/5 killed, 1 live, 1 registered in scope" in out
    assert "src/lib.rs:BinaryOperator:-@2:6-2:12: uncovered and not in" in out
    assert "@2:7-2:12: timeout; the run could not tell it from a survivor" in out
    assert "@2:8-2:12: undecided; the run did not decide it" in out
    assert "@2:9-2:12" not in out, "a skipped mutant is no finding"


def test_an_unviable_mutant_is_counted_apart_and_never_as_a_kill(
    tmp_path: Path, capsys: Out
) -> None:
    states = ["killed", "unviable", "unviable"]
    text = "\n".join(record(status=state, start=[18, 5 + n]) for n, state in enumerate(states))
    crate(tmp_path, records=text)
    assert cargo(tmp_path) == 0
    assert "cargo-mutants: 1/3 killed, 0 live, 0 registered in scope; 2 unviable" in (
        capsys.readouterr().out
    )


def test_a_run_whose_every_mutant_was_unviable_tested_nothing_and_is_red(
    tmp_path: Path, capsys: Out
) -> None:
    states = ["unviable", "unviable", "skipped"]
    text = "\n".join(record(status=state, start=[18, 5 + n]) for n, state in enumerate(states))
    crate(tmp_path, records=text)
    assert cargo(tmp_path) == 1
    out = capsys.readouterr().out
    assert "cargo-mutants: all 2 mutants the run built were unviable, so no test met one" in out
    assert "0/3 killed, 0 live" in out


def test_an_entry_of_any_tool_without_a_position_cannot_say_which_mutant_it_excuses(
    tmp_path: Path, capsys: Out
) -> None:
    (only,) = crate(tmp_path, records=record(end=None))
    assert only.identity == "src/lib.rs:BinaryOperator:-@2:11-2:11", "end defaults to start"
    register(tmp_path, entry("cargo-mutants", "src/lib.rs:BinaryOperator:-", only.function_hash))
    assert cargo(tmp_path) == 1
    assert "register entry has the old identity, without a position" in capsys.readouterr().out


@pytest.mark.parametrize(
    ("line", "problem"),
    [
        ("not json", "not a JSON object"),
        ("[1]", "not a JSON object"),
        (record(file=None), "`file` is not text"),
        (record(file="", mutator=""), "`file` is empty; `mutator` is empty"),
        (record(replacement=3), "`replacement` is not text"),
        (
            record(status="Survived"),
            (
                "`status` is not one of killed, survived, uncovered, timeout, undecided,"
                " unviable, skipped"
            ),
        ),
        (record(start=None), "`start` and `end` are [line, column], whole numbers, lines from 1"),
        (record(start=[0, 1]), "`start` and `end` are [line, column], whole numbers, lines from 1"),
        (record(end=[18]), "`start` and `end` are [line, column], whole numbers, lines from 1"),
        (
            record(end=[18, True]),
            "`start` and `end` are [line, column], whole numbers, lines from 1",
        ),
        (
            record(unit=[19, 20]),
            "`unit` is the [first, last] line of the declaration the mutant sits in",
        ),
        (
            record(unit="17-19"),
            "`unit` is the [first, last] line of the declaration the mutant sits in",
        ),
        (
            record(start=None, unit=[17, 19]),
            "`start` and `end` are [line, column], whole numbers, lines from 1",
        ),
    ],
)
def test_a_line_that_is_no_mutant_is_named_and_red(
    tmp_path: Path, capsys: Out, *, line: str, problem: str
) -> None:
    crate(tmp_path, records=record(status="killed") + "\n" + line + "\n")
    assert cargo(tmp_path) == 1
    assert f"mutants line 2: {problem}\n" in capsys.readouterr().out


def test_a_replacement_may_be_left_out_and_a_missing_file_has_no_hash(tmp_path: Path) -> None:
    text = record(replacement=None, file="src/gone.rs")
    (only,) = crate(tmp_path, records=text)
    assert (only.identity, only.function_hash) == (
        "src/gone.rs:BinaryOperator:@18:11-18:12",
        "unknown",
    )


def test_a_neutral_run_with_no_mutant_is_red_unless_its_files_had_nothing_to_mutate(
    tmp_path: Path, capsys: Out, monkeypatch: pytest.MonkeyPatch
) -> None:
    crate(tmp_path, records="\n")
    assert cargo(tmp_path) == 1
    assert "cargo-mutants: no mutant reported" in capsys.readouterr().out
    assert cargo(tmp_path, "--only", "src/gone.rs") == 1
    assert "no mutant reported" in capsys.readouterr().out
    assert cargo(tmp_path, "--only", f"{RUST},{RUST}") == 0
    assert "cargo-mutants: no mutant in the files it was given" in capsys.readouterr().out
    crate(tmp_path, records="not json\n")
    assert cargo(tmp_path, "--only", RUST) == 1, "a file that could not be read is not an empty run"
    (tmp_path / "mutants.jsonl").unlink()
    assert cargo(tmp_path) == 1
    assert (
        "mutants.jsonl: missing; convert the tool's report to it first" in capsys.readouterr().out
    )
    monkeypatch.setattr("sys.stdin", io.StringIO(record(status="killed")))
    assert run(tmp_path, "--tool", "cargo-mutants", "--mutants", "-") == 0


def test_a_run_without_the_records_is_red(tmp_path: Path, capsys: Out) -> None:
    crate(tmp_path)
    assert run(tmp_path, "--tool", "pitest") == 1
    assert "--mutants is required for pitest: JSON lines" in capsys.readouterr().out


def test_the_changed_scope_of_any_other_tool_is_the_changed_files_that_exist(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(tmp_path, {RUST: "fn a() {}\n", "src/b.rs": "fn b() {}\n"})
    branch(root, "feature/x")
    (root / "src/b.rs").unlink()
    write(root, RUST, "fn a() { }\n")
    write(root, "src/c.rs", "fn c() {}\n")
    commit(root, "refactor: drop b")
    assert run(root, "--tool", "cargo-mutants", "--changed", "--base", "main") == 0
    assert capsys.readouterr().out == "src/c.rs\nsrc/lib.rs\n"


def test_a_changed_scope_with_nothing_changed_prints_nothing(tmp_path: Path, capsys: Out) -> None:
    root = repository(tmp_path, {RUST: "fn a() {}\n"})
    branch(root, "feature/x")
    assert run(root, "--tool", "cargo-mutants", "--changed", "--base", "main") == 0
    assert capsys.readouterr().out == ""


def test_help_prints_the_neutral_record_format_a_tools_converter_writes(capsys: Out) -> None:
    with pytest.raises(SystemExit):
        gate.main(["mutation_survivors.py", "--help"])
    shown = capsys.readouterr().out
    for field in ("``file``", "``mutator``", "``status``", "``start``", "``unit``"):
        assert field in shown
    assert '{"file": ' in shown


def test_changed_ranges_emits_added_and_edited_ranges_and_skips_deletions_binary_and_missing(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(
        tmp_path,
        {
            "src/a.rs": "l1\nl2\nl3\nl4\nl5\nl6\nl7\n",
            "src/del.rs": "a\nb\nc\n",
            "src/gone.rs": "x\ny\n",
            "src/same.rs": "unchanged\n",
            "src/my file.rs": "m1\nm2\nm3\n",
        },
    )
    (root / "assets").mkdir()
    (root / "assets/bin.dat").write_bytes(b"\x00\x01\x02")
    commit(root, "chore(assets): add binary")
    branch(root, "feature/ranges")
    write(root, "src/a.rs", "l1\nl2x\nl3\nl4\nl5x\nl6x\n++ b/fake.rs\nl7\n")
    write(root, "src/del.rs", "a\n")
    (root / "src/gone.rs").unlink()
    write(root, "src/my file.rs", "m1\nm2x\nm3x\n")
    (root / "assets/bin.dat").write_bytes(b"\x00\x01\x03")
    write(root, "src/new.rs", "fn n1() {}\nfn n2() {}\n")
    write(root, "src/empty.rs", "")
    commit(root, "feat(core): edit ranges")
    write(root, "src/untracked.rs", "u1\nu2\nu3\n")
    write(root, "src/empty_untracked.rs", "")
    (root / "assets/untracked.bin").write_bytes(b"\x00\x02")
    assert run(root, "--tool", "cargo-mutants", "--changed", "--ranges", "--base", "main") == 0
    assert capsys.readouterr().out == (
        "src/a.rs:2-2\nsrc/a.rs:5-7\nsrc/my file.rs:2-3\nsrc/new.rs:1-2\nsrc/untracked.rs:1-3\n"
    )
    assert run(root, "--tool", "cargo-mutants", "--changed", "--base", "main") == 0
    assert capsys.readouterr().out == (
        "assets/bin.dat\n"
        "assets/untracked.bin\n"
        "src/a.rs\n"
        "src/del.rs\n"
        "src/empty.rs\n"
        "src/empty_untracked.rs\n"
        "src/my file.rs\n"
        "src/new.rs\n"
        "src/untracked.rs\n"
    )


def test_changed_ranges_without_base_commit_emits_nonempty_text_files(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(tmp_path, {"src/a.src": "line1\nline2\n", "src/empty.src": ""})
    (root / "bin.dat").write_bytes(b"\x00\x01")
    commit(root, "chore(core): add bin")
    root_single = tmp_path / "single"
    root_single.mkdir()
    single = repository(root_single, {"src/a.src": "line1\nline2\n", "src/empty.src": ""})
    (single / "bin.dat").write_bytes(b"\x00\x01")
    assert run(single, "--tool", "any-tool", "--changed", "--ranges") == 0
    assert capsys.readouterr().out == "src/a.src:1-2\n"
    assert run(root, "--tool", "any-tool", "--changed", "--ranges") == 0
    assert capsys.readouterr().out == ""


def test_changed_ranges_with_nothing_changed_prints_nothing(tmp_path: Path, capsys: Out) -> None:
    root = repository(tmp_path, {RUST: "fn a() {}\n"})
    branch(root, "feature/x")
    assert run(root, "--tool", "cargo-mutants", "--changed", "--ranges", "--base", "main") == 0
    assert capsys.readouterr().out == ""


def test_changed_ranges_detects_renames_and_only_emits_edited_lines(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(
        tmp_path,
        {
            "crates/a/src/pure_move.rs": "fn a() -> i32 { 1 }\nfn b() -> i32 { 2 }\n",
            "crates/a/src/edited_move.rs": (
                "fn one() -> i32 { 1 }\n"
                "fn two() -> i32 { 2 }\n"
                "fn three() -> i32 { 3 }\n"
                "fn four() -> i32 { 4 }\n"
                "fn five() -> i32 { 5 }\n"
            ),
        },
    )
    branch(root, "refactor/move-crate")
    (root / "crates/b/src").mkdir(parents=True)
    (root / "crates/a/src/pure_move.rs").rename(root / "crates/b/src/pure_move.rs")
    (root / "crates/a/src/edited_move.rs").unlink()
    write(
        root,
        "crates/b/src/edited_move.rs",
        "fn one() -> i32 { 1 }\n"
        "fn two() -> i32 { 20 }\n"
        "fn three() -> i32 { 3 }\n"
        "fn four() -> i32 { 4 }\n"
        "fn five() -> i32 { 5 }\n",
    )
    commit(root, "refactor(crates): move files")
    assert run(root, "--tool", "cargo-mutants", "--changed", "--ranges", "--base", "main") == 0
    assert capsys.readouterr().out == "crates/b/src/edited_move.rs:2-2\n"


def test_ranges_without_changed_is_rejected(tmp_path: Path) -> None:
    with pytest.raises(SystemExit):
        run(tmp_path, "--tool", "any-tool", "--ranges")


def test_only_with_line_ranges_scopes_register_judging_to_overlapping_units(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    add_surv, mul_surv = twin_report(root, [(4, 12, "survived"), (8, 14, "survived")])
    register(
        root,
        entry("any-tool", add_surv.identity, add_surv.function_hash),
        entry("any-tool", mul_surv.identity, mul_surv.function_hash),
    )
    twin_report(root, [(8, 14, "survived")])
    assert any_tool(root, "--only", "src/a.src:7-8,src/a.src:8-9") == 0
    out = capsys.readouterr().out
    assert "any-tool: 0/1 killed, 1 live, 1 registered in scope" in out
    assert add_surv.identity not in out

    twin_report(root, [(8, 14, "survived"), (8, 16, "survived")])
    assert any_tool(root, "--only", "src/a.src:7-9") == 1
    out = capsys.readouterr().out
    assert "ConditionalExpression:true@2:16-2:21: survived and not in" in out
    assert "register entry is stale" not in out

    write(root, "src/a.src", SOURCE_TEXT.replace("a * b", "a * b + 0"))
    write(
        root,
        "mutants.jsonl",
        json.dumps(
            {
                "file": "src/a.src",
                "mutator": "BinaryOperator",
                "replacement": "-",
                "status": "killed",
                "start": [8, 16],
                "end": [8, 17],
            }
        )
        + "\n",
    )
    assert any_tool(root, "--only", "src/a.src:8-8") == 1
    out = capsys.readouterr().out
    assert f"{mul_surv.identity}: register entry is stale" in out
    assert add_surv.identity not in out

    write(root, "src/b.src", "export function sub(a, b) {\n  return a - b;\n}\n")
    write(
        root,
        "mutants.jsonl",
        json.dumps(
            {
                "file": "src/b.src",
                "mutator": "BinaryOperator",
                "replacement": "+",
                "status": "killed",
                "start": [2, 11],
                "end": [2, 12],
            }
        )
        + "\n",
    )
    assert any_tool(root, "--only", "src/a.src:8-8", "src/b.src:1-3") == 1
    out = capsys.readouterr().out
    assert f"{mul_surv.identity}: register entry is stale" in out
    assert add_surv.identity not in out

    write(root, "mutants.jsonl", "")
    assert any_tool(root, "--only", "src/a.src:8-8") == 1
    out = capsys.readouterr().out
    assert f"{mul_surv.identity}: register entry is stale" in out
    assert add_surv.identity not in out


def test_only_with_line_range_and_zero_mutants_on_unchanged_rest_is_green(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    (add_surv,) = twin_report(root, [(4, 12, "survived")])
    register(root, entry("any-tool", add_surv.identity, add_surv.function_hash))
    write(root, "src/a.src", SOURCE_TEXT + "\n// trailing note\n")
    write(root, "mutants.jsonl", "")
    assert any_tool(root, "--only", "src/a.src:10-11") == 0
    assert "any-tool: no mutant in the files it was given; nothing to mutate yet" in (
        capsys.readouterr().out
    )


def test_only_whole_file_and_mixed_scopes_preserve_whole_file_judging(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    add_surv, mul_surv = twin_report(root, [(4, 12, "survived"), (8, 14, "survived")])
    register(
        root,
        entry("any-tool", add_surv.identity, add_surv.function_hash),
        entry("any-tool", mul_surv.identity, mul_surv.function_hash),
    )
    twin_report(root, [(8, 14, "survived")])
    assert any_tool(root, "--only", "src/a.src") == 1
    assert f"{add_surv.identity}: register entry is stale" in capsys.readouterr().out

    assert any_tool(root, "--only", "src/a.src:7-9,src/a.src") == 1
    assert f"{add_surv.identity}: register entry is stale" in capsys.readouterr().out

    assert any_tool(root, "--only", "src/a.src,src/a.src:7-9") == 1
    assert f"{add_surv.identity}: register entry is stale" in capsys.readouterr().out

    write(root, "src/b.src", "export function sub(a, b) {\n  return a - b;\n}\n")
    write(
        root,
        "mutants.jsonl",
        json.dumps(
            {
                "file": "src/b.src",
                "mutator": "BinaryOperator",
                "replacement": "+",
                "status": "killed",
                "start": [2, 11],
                "end": [2, 12],
            }
        )
        + "\n",
    )
    assert any_tool(root, "--only", "src/a.src:8-8") == 1
    out = capsys.readouterr().out
    assert f"{mul_surv.identity}: register entry is stale" in out
    assert add_surv.identity not in out


@pytest.mark.parametrize(
    "bad_scope",
    [
        "src/a.src:0-5",
        "src/a.src:5-3",
        "src/a.src:a-b",
        "src/a.src:1-b",
        "src/a.src:10",
        "src/a.src:",
        ":1-2",
    ],
)
def test_only_malformed_range_is_named_and_red(tmp_path: Path, capsys: Out, bad_scope: str) -> None:
    crate(tmp_path)
    assert cargo(tmp_path, "--only", bad_scope) == 1
    out = capsys.readouterr().out
    assert f"{bad_scope}: invalid line range" in out
    assert "mutation: red" in out


def test_only_allows_colon_in_directory_name_without_range_suffix(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    write(root, "dir:1/a.src", SOURCE_TEXT)
    write(root, "mutants.jsonl", "")
    assert any_tool(root, "--only", "dir:1/a.src") == 0
    assert "any-tool: no mutant in the files it was given" in capsys.readouterr().out


def test_profile_is_omitted_without_profile_fields_or_when_total_duration_is_zero(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    text = record(file="src/a.src", status="killed", start=[4, 10], end=[4, 11]) + "\n"
    write(root, "mutants.jsonl", text)
    assert any_tool(root) == 0
    without_fields = capsys.readouterr().out
    assert "profile:" not in without_fields

    zero_text = record(file="src/a.src", status="killed", start=[4, 10], end=[4, 11], duration=0)
    write(root, "mutants.jsonl", zero_text + "\n")
    assert any_tool(root) == 0
    assert capsys.readouterr().out == without_fields


def test_duration_profile_reports_slowest_tenth_and_top_files(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    for path in ("src/a.src", "src/b.src", "src/c.src", "src/d.src", "src/e.src"):
        write(root, path, SOURCE_TEXT)
    rows = [
        ("src/d.src", 10.0),
        ("src/d.src", 5.0),
        ("src/a.src", 2.0),
        ("src/b.src", 2.0),
        ("src/c.src", 2.0),
        ("src/e.src", 0.0),
        ("src/a.src", 0.5),
        ("src/b.src", 0.5),
        ("src/c.src", 0.5),
        ("src/d.src", 0.5),
        ("src/d.src", 0.5),
    ]
    lines = [
        record(file=path, status="killed", start=[4, 10 + n], end=[4, 11 + n], duration=secs)
        for n, (path, secs) in enumerate(rows)
    ]
    write(root, "mutants.jsonl", "\n".join(lines) + "\n")
    assert any_tool(root) == 0
    out = capsys.readouterr().out
    assert (
        "mutation: profile: slowest 10% of mutants took 64% of the time; "
        "slowest files: src/d.src 16.0s (68%), src/a.src 2.5s (11%), src/b.src 2.5s (11%)"
    ) in out
    assert "src/c.src" not in out
    assert "src/e.src" not in out

    single = record(file="src/a.src", status="killed", start=[4, 10], end=[4, 11], duration=2.5)
    write(root, "mutants.jsonl", single + "\n")
    assert any_tool(root) == 0
    single_out = capsys.readouterr().out
    assert (
        "mutation: profile: slowest 10% of mutants took 100% of the time; "
        "slowest files: src/a.src 2.5s (100%)"
    ) in single_out


def test_tests_completed_profile_reports_mean_tests_per_mutant(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    counts = [19, 19, 19, 19, 19, 19, 19, 19, 19, 19.3]
    lines = [
        record(
            file="src/a.src",
            status="killed",
            start=[4, 10 + n],
            end=[4, 11 + n],
            tests_completed=c,
        )
        for n, c in enumerate(counts)
    ]
    write(root, "mutants.jsonl", "\n".join(lines) + "\n")
    assert any_tool(root) == 0
    out = capsys.readouterr().out
    assert "mutation: profile: mean 19.03 tests per mutant\n" in out


def test_profile_combines_duration_and_tests_completed(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    write(root, "src/b.src", SOURCE_TEXT)
    lines = [
        record(
            file="src/a.src",
            status="killed",
            start=[4, 10],
            end=[4, 11],
            duration=8.0,
            tests_completed=12,
        ),
        record(
            file="src/b.src",
            status="killed",
            start=[4, 12],
            end=[4, 13],
            duration=2.0,
            tests_completed=9,
        ),
    ]
    write(root, "mutants.jsonl", "\n".join(lines) + "\n")
    assert any_tool(root) == 0
    out = capsys.readouterr().out
    assert (
        "mutation: profile: slowest 10% of mutants took 80% of the time; "
        "slowest files: src/a.src 8.0s (80%), src/b.src 2.0s (20%); "
        "mean 10.50 tests per mutant\n"
    ) in out


@pytest.mark.parametrize(
    "bad_value",
    [True, False, -1, -0.5, "3.0", [1], {"v": 1}, float("nan"), float("inf"), float("-inf")],
)
def test_malformed_optional_profile_fields_are_ignored(
    tmp_path: Path, capsys: Out, bad_value: object
) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    bad = record(
        file="src/a.src",
        status="killed",
        start=[4, 10],
        end=[4, 11],
        duration=bad_value,
        tests_completed=bad_value,
    )
    write(root, "mutants.jsonl", bad + "\n")
    assert any_tool(root) == 0
    out = capsys.readouterr().out
    assert "profile:" not in out
    assert "mutation: green" in out

    good = record(
        file="src/a.src",
        status="killed",
        start=[4, 12],
        end=[4, 13],
        duration=4.0,
        tests_completed=6,
    )
    write(root, "mutants.jsonl", bad + "\n" + good + "\n")
    assert any_tool(root) == 0
    combined_out = capsys.readouterr().out
    assert (
        "mutation: profile: slowest 10% of mutants took 100% of the time; "
        "slowest files: src/a.src 4.0s (100%); mean 6.00 tests per mutant\n"
    ) in combined_out


def test_tests_completed_emits_ratchet_work_line_and_omits_when_absent(
    tmp_path: Path, capsys: Out
) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    no_tests = record(file="src/a.src", status="killed", start=[4, 10], end=[4, 11])
    write(root, "mutants.jsonl", no_tests + "\n")
    assert any_tool(root) == 0
    assert "ratchet-work:" not in capsys.readouterr().out

    counts = [19, 19, 19, 19, 19, 19, 19, 19, 19, 19.3]
    lines = [
        record(
            file="src/a.src",
            status="killed",
            start=[4, 10 + n],
            end=[4, 11 + n],
            tests_completed=c,
        )
        for n, c in enumerate(counts)
    ]
    write(root, "mutants.jsonl", "\n".join(lines) + "\n")
    assert any_tool(root) == 0
    assert "ratchet-work: tests-per-mutant 19.03\n" in capsys.readouterr().out

    zero = record(file="src/a.src", status="killed", start=[4, 10], end=[4, 11], tests_completed=0)
    write(root, "mutants.jsonl", zero + "\n")
    assert any_tool(root) == 0
    assert "ratchet-work: tests-per-mutant 0\n" in capsys.readouterr().out


def test_black_box_vs_white_box_kill_rate_split_and_threshold(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    lines = [
        record(
            file="src/a.src",
            status="killed",
            start=[4, 10],
            end=[4, 11],
            killed_by="tests/acceptance/test_flow.py::test_ok",
        ),
        record(
            file="src/a.src",
            status="timeout",
            start=[4, 12],
            end=[4, 13],
            killed_by=["./tests/unit/test_a.py", r"tests\contracts\test_api.py"],
        ),
        record(
            file="src/a.src",
            status="killed",
            start=[4, 14],
            end=[4, 15],
            killed_by=["tests/unit/test_a.py", "", 123],
        ),
        record(
            file="src/a.src",
            status="killed",
            start=[4, 16],
            end=[4, 17],
            killed_by=42,
        ),
        record(
            file="src/a.src",
            status="survived",
            start=[4, 18],
            end=[4, 19],
        ),
    ]
    write(root, "mutants.jsonl", "\n".join(lines) + "\n")
    mutants, unread = gate.neutral_mutants((root / "mutants.jsonl").read_text(), root)
    assert unread == []
    survived = next(m for m in mutants if m.status == "survived")
    register(root, entry("any-tool", survived.identity, survived.function_hash))

    assert any_tool(root, "--min-black-box-kill-rate", "0.4") == 0
    out = capsys.readouterr().out
    expected_split = (
        "mutation: kill-rate: overall 80.0% (4/5), "
        "black-box 40.0% (2/5), white-box-only 20.0% (1/5)"
    )
    assert expected_split in out

    assert any_tool(root, "--min-black-box-kill-rate", "0.5") == 1
    out = capsys.readouterr().out
    assert "any-tool: black-box kill rate 40.0% (2/5) is below minimum 50.0%" in out

    assert (
        any_tool(
            root,
            "--black-box-prefix",
            "tests/unit,tests/acceptance",
            "--min-black-box-kill-rate",
            "0.6",
        )
        == 0
    )
    out = capsys.readouterr().out
    assert "black-box 60.0% (3/5), white-box-only 0.0% (0/5)" in out


def test_black_box_kill_rate_json_output_and_validation(tmp_path: Path, capsys: Out) -> None:
    root = tmp_path
    write(root, "src/a.src", SOURCE_TEXT)
    lines = [
        record(
            file="src/a.src",
            status="killed",
            start=[4, 10],
            end=[4, 11],
            killed_by="tests/acceptance/test_flow.py::test_ok",
        ),
        record(
            file="src/a.src",
            status="killed",
            start=[4, 14],
            end=[4, 15],
            killed_by=["tests/unit/test_a.py"],
        ),
        record(
            file="src/a.src",
            status="killed",
            start=[4, 16],
            end=[4, 17],
            killed_by=42,
        ),
    ]
    write(root, "mutants.jsonl", "\n".join(lines) + "\n")

    assert any_tool(root, "--black-box-prefix", "/", "--json") == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["green"] is True
    assert payload["mutants"] == 3
    assert payload["tested"] == 3
    assert payload["overall_killed"] == 3
    assert payload["overall_kill_rate"] == 1.0
    assert payload["black_box_killed"] == 0
    assert payload["white_box_only_killed"] == 2

    assert any_tool(root, "--min-black-box-kill-rate", "0.5", "--json") == 1
    red_payload = json.loads(capsys.readouterr().out)
    assert red_payload["green"] is False
    assert any("below minimum 50.0%" in p for p in red_payload["problems"])

    empty_split = gate.classify_kills([])
    assert (
        empty_split.overall_rate,
        empty_split.black_box_rate,
        empty_split.white_box_only_rate,
    ) == (0.0, 0.0, 0.0)

    write(root, "empty.jsonl", "")
    assert (
        run(root, "--tool", "any-tool", "--mutants", "empty.jsonl", "--only", "src/a.src", "--json")
        == 0
    )
    empty_payload = json.loads(capsys.readouterr().out)
    assert empty_payload["green"] is True
    assert empty_payload["mutants"] == 0

    assert run(root, "--tool", "any-tool", "--json") == 1
    missing_payload = json.loads(capsys.readouterr().out)
    assert missing_payload["green"] is False

    for bad_rate in ("-0.1", "1.5", "nan"):
        with pytest.raises(SystemExit):
            any_tool(root, "--min-black-box-kill-rate", bad_rate)
