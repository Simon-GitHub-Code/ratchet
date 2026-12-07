import re
import shutil
from pathlib import Path

import pytest

import conformance
import markers
import suppressions
from tests.repos import branch, commit, git, repository, write
from tests.test_conformance import pristine

Out = pytest.CaptureFixture[str]

KINDS = """\
## Suppressions

| Kind | Pattern | Rule |
| --- | --- | --- |
| silence | `SILENCE-IT\\b` | rises |
| quiet | `QUIET\\|HUSH` | rises |
| focus | `ONLY-THIS` | never |

| Question | Kinds |
| --- | --- |
| lint, near-all rules | `silence`, `quiet` |
| unit, property and fitness tests | `focus` |
| strict types | none: this checker has no directive that skips a line |
"""
BINDING = f"# Binding\n\n{KINDS}"


def run(root: Path) -> int:
    return suppressions.main(["gate", "--root", str(root)])


def parsed(text: str = BINDING) -> suppressions.Spec:
    spec = suppressions.parse(text)
    assert spec is not None
    return spec


def test_a_binding_without_the_section_has_no_spec() -> None:
    assert suppressions.parse("# Binding\n") is None
    assert suppressions.parse(None) is None


def test_the_section_gives_kinds_with_their_rules_and_the_kinds_that_silence_each_question() -> (
    None
):
    spec = parsed()
    assert spec.problems == ()
    assert [(k.name, k.pattern, k.rule) for k in spec.kinds] == [
        ("silence", "SILENCE-IT\\b", "rises"),
        ("quiet", "QUIET|HUSH", "rises"),
        ("focus", "ONLY-THIS", "never"),
    ]
    assert spec.silenced == {
        "lint, near-all rules": ("silence", "quiet"),
        "unit, property and fitness tests": ("focus",),
        "strict types": (),
    }


@pytest.mark.parametrize(
    ("old", "new", "problem"),
    [
        (
            "| silence | `SILENCE-IT\\b` | rises |",
            "| silence | <`pattern`> | rises |",
            "placeholder",
        ),
        ("| quiet |", "| silence |", "'silence' is listed twice"),
        ("`(`" if False else "`ONLY-THIS`", "`(`", "needs one backticked extended regex"),
        ("`ONLY-THIS`", "ONLY-THIS", "needs one backticked extended regex"),
        ("`ONLY-THIS` | never", "`ONLY-THIS` | sometimes", "write `rises`, `never` or `kept`"),
        ("`silence`, `quiet`", "`silence`, `ghost`", "names the kind 'ghost', which has no row"),
        ("`silence`, `quiet`", "silence", "names no kind"),
        ("none: this checker has no directive that skips a line", "none: x", "says none with no"),
        ("| strict types | none", "| <question> | none", "still has the template's placeholder"),
        ("| Kind | Pattern | Rule |", "| Name | Pattern | Rule |", "lacks its table"),
        ("| Question | Kinds |", "| Question | Rows |", "lacks its table"),
    ],
)
def test_a_section_that_is_unfilled_or_malformed_says_what_is_wrong(
    old: str, new: str, problem: str
) -> None:
    assert old in BINDING, old
    spec = parsed(BINDING.replace(old, new, 1))
    assert any(problem in line for line in spec.problems), spec.problems


def test_a_pattern_is_valid_when_the_search_command_takes_it() -> None:
    assert suppressions.valid("a|b")
    assert not suppressions.valid("(")


def project(tmp_path: Path, files: dict[str, str] | None = None) -> Path:
    root = repository(tmp_path, {"docs/process/binding.md": BINDING, **(files or {})})
    commit(root, "feat(core): second")
    branch(root)
    return root


def test_a_kind_that_rises_is_red_and_one_that_is_paid_down_is_green(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path, {"a.txt": "x SILENCE-IT\nQUIET\n"})
    assert run(root) == 0
    write(root, "a.txt", "x SILENCE-IT\nQUIET\nHUSH\n")
    assert run(root) == 1
    assert "quiet: rose from 1 to 2" in capsys.readouterr().out
    write(root, "a.txt", "x SILENCE-IT\n")
    assert run(root) == 0


def test_an_untracked_file_counts_and_a_longer_word_does_not_match_a_bounded_pattern(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path)
    write(root, "new.txt", "SILENCE-ITS\n")
    assert run(root) == 0
    write(root, "new.txt", "SILENCE-IT\n")
    assert run(root) == 1
    assert "silence: rose from 0 to 1" in capsys.readouterr().out


def test_a_kept_kind_is_neither_counted_nor_red_wherever_it_matches(
    tmp_path: Path, capsys: Out
) -> None:
    kept = BINDING.replace("| focus |", "| interpreter | `^RUN-WITH ` | kept |\n| focus |")
    assert [kind.rule for kind in parsed(kept).kinds if kind.name == "interpreter"] == ["kept"]
    root = repository(tmp_path, {"docs/process/binding.md": kept, "a.txt": "RUN-WITH this\n"})
    branch(root)
    write(root, "a.txt", "RUN-WITH this\nRUN-WITH that\n")
    assert run(root) == 0
    assert "interpreter" not in capsys.readouterr().out


def test_a_never_kind_fails_wherever_it_matches_and_names_the_line(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path)
    write(root, "t.txt", "one\nONLY-THIS here\n")
    assert run(root) == 1
    assert "focus at t.txt:2:ONLY-THIS here" in capsys.readouterr().out


def test_the_binding_that_quotes_every_pattern_is_not_searched(tmp_path: Path) -> None:
    root = project(tmp_path)
    assert suppressions.counts(root, None, parsed().kinds) == {"silence": 0, "quiet": 0}
    assert suppressions.focused(root, parsed().kinds) == []


def test_a_change_cannot_loosen_its_own_judge(tmp_path: Path, capsys: Out) -> None:
    root = project(tmp_path)
    write(root, "docs/process/binding.md", BINDING.replace("| focus | `ONLY-THIS` | never |\n", ""))
    write(root, "a.txt", "ONLY-THIS and SILENCE-IT\n")
    assert run(root) == 1
    out = capsys.readouterr().out
    assert "focus at a.txt:1" in out, "a never kind the head dropped is still held"
    assert "silence: rose from 0 to 1" in out


def test_a_change_that_drops_a_rises_kind_from_the_table_still_has_it_counted(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path)
    write(
        root,
        "docs/process/binding.md",
        BINDING.replace("| silence | `SILENCE-IT\\b` | rises |\n", ""),
    )
    write(root, "a.txt", "SILENCE-IT\n")
    assert run(root) == 1
    assert "silence: rose from 0 to 1" in capsys.readouterr().out


def test_a_merge_base_with_no_section_counts_nothing_and_says_so(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": "# Binding\n"})
    commit(root, "feat(core): second")
    branch(root)
    write(root, "docs/process/binding.md", BINDING)
    write(root, "a.txt", "SILENCE-IT\n")
    assert run(root) == 0
    out = capsys.readouterr().out
    assert "the merge base's binding has no Suppressions section: none counted" in out


def test_a_repository_with_no_base_yet_counts_nothing(tmp_path: Path, capsys: Out) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": BINDING, "a.txt": "SILENCE-IT\n"})
    assert run(root) == 0
    assert capsys.readouterr().out == "suppressions: green\n"


def test_nowhere_to_look_is_not_a_finding(tmp_path: Path) -> None:
    assert suppressions.focused(tmp_path / "nowhere", parsed().kinds) == []


def test_the_search_the_markers_gate_shares_can_leave_a_path_out(tmp_path: Path) -> None:
    root = repository(tmp_path, {"a.txt": "TODO\n", "skip.txt": "TODO\n"})
    assert markers.grep_count(root, "TODO", None) == 2
    assert markers.grep_count(root, "TODO", None, outside="skip.txt") == 1


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    shutil.copytree(pristine(), tmp_path / "repo", symlinks=True)
    return tmp_path / "repo"


def found(root: Path) -> list[str]:
    return [
        f.problem for f in conformance.findings(root) if f.stops == conformance.SUPPRESSIONS_STOPS
    ]


def rebind(root: Path, old: str, new: str) -> None:
    path = root / "docs/process/binding.md"
    text = path.read_text(encoding="utf-8")
    assert old in text, old
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


def test_the_adopted_template_with_its_section_filled_is_green(repo: Path) -> None:
    assert found(repo) == []


def test_a_bound_gate_the_directives_can_silence_must_say_which_kinds(repo: Path) -> None:
    row = f"| strict types | `{conformance.SELF_TEST_KIND}` |\n"
    rebind(repo, row, "")
    [problem] = found(repo)
    assert "gate 'strict types' is bound to a tool" in problem


def test_a_gate_with_no_tool_bound_needs_no_line(repo: Path) -> None:
    path = repo / "docs/process/binding.md"
    text = path.read_text(encoding="utf-8")
    path.write_text(
        re.sub(
            r"^(\| strict types \| )[^|]*(\| 0 \|)",
            r"\1later: not yet \2",
            text,
            flags=re.MULTILINE,
        ),
        encoding="utf-8",
    )
    row = f"| strict types | `{conformance.SELF_TEST_KIND}` |\n"
    rebind(repo, row, "")
    assert found(repo) == []


def test_a_binding_without_the_section_is_given_the_templates(repo: Path) -> None:
    rebind(repo, "## Suppressions", "## Silenced")
    [problem] = found(repo)
    assert "has no '## Suppressions' section" in problem


def test_a_malformed_kind_is_red(repo: Path) -> None:
    rebind(
        repo,
        f"| {conformance.SELF_TEST_KIND} | `self-test: silence` | rises |",
        "| k | `(` | rises |",
    )
    assert any("needs one backticked extended regex" in p for p in found(repo))


def test_a_pattern_edged_with_punctuation_counts_inside_a_word(tmp_path: Path, capsys: Out) -> None:
    binding = BINDING.replace("`QUIET\\|HUSH`", "`HUSH\\(`")
    assert "HUSH\\(" in binding
    root = repository(tmp_path, {"docs/process/binding.md": binding, "a.txt": "plain\n"})
    commit(root, "feat(core): second")
    branch(root)
    write(root, "a.txt", "call.HUSH(arg)\n")
    assert run(root) == 1
    assert "quiet: rose from 0 to 1" in capsys.readouterr().out


def run_staged(root: Path) -> int:
    return suppressions.main(["gate", "--root", str(root), "--staged"])


def test_staged_ignores_unstaged_and_untracked_files_and_catches_staged_rises_and_focus(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path, {"a.txt": "x SILENCE-IT\n"})
    assert run_staged(root) == 0
    assert "suppressions: green against" in capsys.readouterr().out
    write(root, "a.txt", "x SILENCE-IT\nSILENCE-IT\nONLY-THIS\n")
    write(root, "untracked.txt", "SILENCE-IT\nONLY-THIS\n")
    assert run_staged(root) == 0
    capsys.readouterr()
    git(root, "add", "a.txt")
    assert run_staged(root) == 1
    out = capsys.readouterr().out
    assert "focus at a.txt:3:ONLY-THIS" in out
    assert "silence: rose from 1 to 2" in out


def test_staged_deletion_offsets_addition_and_binding_is_read_from_index(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path, {"a.txt": "SILENCE-IT\n", "b.txt": "plain\n"})
    git(root, "rm", "-q", "a.txt")
    write(root, "b.txt", "SILENCE-IT\n")
    git(root, "add", "b.txt")
    write(root, "docs/process/binding.md", "# Binding\n")
    assert run_staged(root) == 0
    capsys.readouterr()
    write(root, "b.txt", "SILENCE-IT\nNEW-FOCUS\n")
    git(root, "add", "b.txt")
    write(
        root,
        "docs/process/binding.md",
        BINDING.replace(
            "| focus | `ONLY-THIS` | never |\n",
            "| focus | `ONLY-THIS` | never |\n| extra | `NEW-FOCUS` | never |\n",
        ),
    )
    git(root, "add", "docs/process/binding.md")
    assert run_staged(root) == 1
    assert "extra at b.txt:2:NEW-FOCUS" in capsys.readouterr().out


def test_staged_chunks_over_200_paths_and_handles_missing_base_or_section(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": BINDING})
    write(root, "init.txt", "SILENCE-IT\n")
    git(root, "add", "init.txt")
    assert run_staged(root) == 0
    assert capsys.readouterr().out == "suppressions: green\n"
    write(root, "init.txt", "ONLY-THIS\n")
    git(root, "add", "init.txt")
    assert run_staged(root) == 1
    assert "focus at init.txt:1:ONLY-THIS" in capsys.readouterr().out
    write(root, "init.txt", "plain\n")
    commit(root, "feat(core): second")
    branch(root)
    for i in range(205):
        write(root, f"f{i:03d}.txt", "SILENCE-IT\n" if i == 204 else "ok\n")
    git(root, "add", "-A")
    assert run_staged(root) == 1
    assert "silence: rose from 0 to 1" in capsys.readouterr().out
    write(root, "f204.txt", "ONLY-THIS\n")
    git(root, "add", "f204.txt")
    assert run_staged(root) == 1
    assert "focus at f204.txt:1:ONLY-THIS" in capsys.readouterr().out


def test_staged_with_base_lacking_section_counts_nothing_and_checks_never(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": "# Binding\n"})
    commit(root, "feat(core): second")
    branch(root)
    write(root, "docs/process/binding.md", BINDING)
    write(root, "a.txt", "SILENCE-IT\n")
    git(root, "add", "-A")
    assert run_staged(root) == 0
    out = capsys.readouterr().out
    assert "the merge base's binding has no Suppressions section: none counted" in out
    write(root, "a.txt", "ONLY-THIS\n")
    git(root, "add", "a.txt")
    assert run_staged(root) == 1
    assert "focus at a.txt:1:ONLY-THIS" in capsys.readouterr().out


def test_staged_matches_bracketed_route_filenames_literally(tmp_path: Path, capsys: Out) -> None:
    root = project(tmp_path, {"app/[id]/page.txt": "plain\n"})
    write(root, "app/[id]/page.txt", "SILENCE-IT\nONLY-THIS\n")
    git(root, "add", "app/[id]/page.txt")
    assert run_staged(root) == 1
    out = capsys.readouterr().out
    assert "focus at app/[id]/page.txt:2:ONLY-THIS" in out
    assert "silence: rose from 0 to 1" in out


@pytest.mark.parametrize(
    ("line", "expected", "problem"),
    [
        (
            "- Exclude: `lib/*.options.dart`, `**/*.g.dart`\n",
            ("lib/*.options.dart", "**/*.g.dart"),
            "",
        ),
        ("- Exclude: none: this stack generates no files with suppression headers\n", (), ""),
        ("- Exclude: <globs>\n", (), ""),
        ("- Exclude: none: short\n", (), "needs the reason"),
        ("- Exclude: lib/*.options.dart\n", (), "names its globs in backticks"),
        ("- Exclude: `/etc/passwd`\n", (), "specific relative glob"),
        ("- Exclude: `../escape.dart`\n", (), "specific relative glob"),
        ("- Exclude: `**`\n", (), "specific relative glob"),
    ],
)
def test_optional_exclude_bullet_parses_and_validates(
    line: str, expected: tuple[str, ...], problem: str
) -> None:
    spec = parsed(BINDING + "\n" + line)
    assert spec.excludes == expected
    if problem:
        assert any(problem in item for item in spec.problems), spec.problems
    else:
        assert spec.problems == ()


def test_excluded_generated_files_do_not_count_in_tree_or_staged(
    tmp_path: Path, capsys: Out
) -> None:
    binding = BINDING + "\n- Exclude: `lib/*.options.dart`, `**/*.g.dart`\n"
    root = repository(tmp_path, {"docs/process/binding.md": binding, "lib/app.dart": "ok\n"})
    commit(root, "feat(core): second")
    branch(root)
    write(root, "lib/main.server.options.dart", "SILENCE-IT\nONLY-THIS\n")
    write(root, "lib/sub/model.g.dart", "QUIET\n")
    assert run(root) == 0
    git(root, "add", "lib/main.server.options.dart", "lib/sub/model.g.dart")
    assert run_staged(root) == 0
    capsys.readouterr()
    write(root, "lib/app.dart", "SILENCE-IT\nONLY-THIS\n")
    assert run(root) == 1
    out = capsys.readouterr().out
    assert "focus at lib/app.dart:2:ONLY-THIS" in out
    assert "silence: rose from 0 to 1" in out
    git(root, "add", "lib/app.dart")
    assert run_staged(root) == 1
    out = capsys.readouterr().out
    assert "focus at lib/app.dart:2:ONLY-THIS" in out
    assert "silence: rose from 0 to 1" in out


def test_a_change_cannot_add_an_exclude_to_hide_its_own_suppressions(
    tmp_path: Path, capsys: Out
) -> None:
    root = project(tmp_path)
    write(root, "docs/process/binding.md", BINDING + "\n- Exclude: `lib/*.dart`\n")
    write(root, "lib/sneak.dart", "SILENCE-IT\nONLY-THIS\n")
    assert run(root) == 1
    out = capsys.readouterr().out
    assert "focus at lib/sneak.dart:2:ONLY-THIS" in out
    assert "silence: rose from 0 to 1" in out
    git(root, "add", "docs/process/binding.md", "lib/sneak.dart")
    assert run_staged(root) == 1
    out = capsys.readouterr().out
    assert "focus at lib/sneak.dart:2:ONLY-THIS" in out
    assert "silence: rose from 0 to 1" in out


def test_conformance_flags_a_malformed_suppressions_exclude(repo: Path) -> None:
    path = repo / "docs/process/binding.md"
    text = path.read_text(encoding="utf-8")
    anchor = "## Suppressions\n"
    assert anchor in text
    path.write_text(text.replace(anchor, anchor + "\n- Exclude: `**`\n", 1), encoding="utf-8")
    assert any("specific relative glob" in p for p in found(repo))


def test_counts_honors_excludes_and_focused_handles_zero_or_multiple_never_kinds(
    tmp_path: Path, capsys: Out
) -> None:
    extra = BINDING.replace(
        "| focus | `ONLY-THIS` | never |\n",
        "| focus | `ONLY-THIS` | never |\n| second | `STOP-HERE` | never |\n",
    )
    root = repository(
        tmp_path,
        {"docs/process/binding.md": extra, "a.txt": "SILENCE-IT\n", "skip.g.dart": "SILENCE-IT\n"},
    )
    commit(root, "feat(core): second")
    branch(root)
    spec = parsed(extra)
    assert suppressions.counts(root, None, spec.kinds, excludes=("*.g.dart",)) == {
        "silence": 1,
        "quiet": 0,
    }
    assert suppressions.focused(root, tuple(k for k in spec.kinds if k.rule != "never")) == []
    assert suppressions.focused(root, spec.kinds) == []
    write(root, "b.txt", "plain\n")
    git(root, "add", "b.txt")
    assert run_staged(root) == 0
    capsys.readouterr()
    write(root, "b.txt", "STOP-HERE\n")
    assert run(root) == 1
    assert "second at b.txt:1:STOP-HERE" in capsys.readouterr().out


def test_worktree_diff_only_skips_unchanged_files_and_offsets_deletions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: Out
) -> None:
    root = project(tmp_path, {"keep.txt": "SILENCE-IT\n", "drop.txt": "SILENCE-IT\n"})
    calls: list[tuple[str, ...]] = []
    real_git = suppressions.gatelib.git

    def tracked_git(repo_root: Path, *args: str, errors: str | None = None) -> str | None:
        calls.append(args)
        return real_git(repo_root, *args, errors=errors)

    monkeypatch.setattr(suppressions.gatelib, "git", tracked_git)
    assert run(root) == 0
    assert not any("grep" in args and "-c" in args for args in calls)
    calls.clear()
    write(root, "clean.txt", "nothing here\n")
    assert run(root) == 0
    assert not any("grep" in args and "-c" in args for args in calls)
    (root / "drop.txt").unlink()
    write(root, "clean.txt", "SILENCE-IT\n")
    assert run(root) == 0
    capsys.readouterr()
    write(root, "clean.txt", "SILENCE-IT\nSILENCE-IT\n")
    assert run(root) == 1
    assert "silence: rose from 1 to 2" in capsys.readouterr().out


def test_parse_batches_pattern_validation_with_one_spawn(monkeypatch: pytest.MonkeyPatch) -> None:
    suppressions._valid_all.cache_clear()  # noqa: SLF001 # -- reset cache for call-count check
    calls: list[list[str]] = []
    real_run = suppressions.subprocess.run

    def tracked_run(cmd: list[str], *args: object, **kwargs: object) -> object:
        calls.append(cmd)
        return real_run(cmd, *args, **kwargs)  # type: ignore[call-overload]

    monkeypatch.setattr(suppressions.subprocess, "run", tracked_run)
    assert parsed().problems == ()
    assert len(calls) == 1
    empty_table = (
        BINDING.replace("| silence | `SILENCE-IT\\b` | rises |\n", "")
        .replace("| quiet | `QUIET\\|HUSH` | rises |\n", "")
        .replace("| focus | `ONLY-THIS` | never |\n", "")
    )
    assert suppressions.parse(empty_table) is not None
    assert len(calls) == 1
