from pathlib import Path

import pytest

import coverage_groups
from tests.repos import branch, commit, repository, write

THRESHOLDS = """# thresholds
[python.coverage.core]
paths = ["src/core/**"]
absolute = true

[python.coverage.app]
paths = ["src/app/**"]
line = 50.0

[ceilings.seconds]
tier0 = 60
"""


def report(root: Path, *, core_hits: int = 1, app_hits: int = 1, extra: str = "") -> Path:
    def cls(filename: str, hits: int) -> str:
        return (
            f'<class filename="{filename}"><lines><line number="1" hits="{hits}"/>'
            f'<line number="2" hits="1" branch="true" condition-coverage="50% (1/2)"/>'
            "</lines></class>"
        )

    xml = (
        f"<coverage><sources><source>{root}</source></sources><packages><package><classes>"
        f"{cls('src/core/a.py', core_hits)}{cls('src/app/b.py', app_hits)}{extra}"
        "</classes></package></packages></coverage>"
    )
    path = root / "coverage.xml"
    path.write_text(xml)
    return path


def binding(kinds: str) -> str:
    return (
        "# Binding\n\n## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n"
        "| skip | `skip-marker\\|ignore-next` | rises |\n\n| Question | Kinds |\n| --- | --- |\n"
        f"| coverage, absolute and ratcheted | {kinds} |\n"
    )


def project(tmp_path: Path, thresholds: str = THRESHOLDS, kinds: str = "`skip`") -> Path:
    write(tmp_path, "docs/process/binding.md", binding(kinds))
    write(tmp_path, "quality/thresholds.toml", thresholds)
    write(tmp_path, "src/core/a.py", "x = 1\ny = 2\n")
    write(tmp_path, "src/app/b.py", "x = 1\ny = 2\n")
    return tmp_path


FIXTURES = Path(__file__).parent / "fixtures"
LCOV = (
    "TN:\nSF:{root}/src/core/a.py\nDA:1,{core}\nDA:2,1,checksum\nBRDA:2,0,0,1\n"
    "BRDA:2,0,1,{taken}\nend_of_record\nSF:src/app/b.py\nDA:1,1\nDA:2,0\nend_of_record\n"
)


def test_an_lcov_tracefile_is_judged_as_a_cobertura_report_is(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path, THRESHOLDS.replace("line = 50.0\n", "line = 50.0\nbranch = 100.0\n"))
    info = root / "coverage.info"
    info.write_text(LCOV.format(root=root, core=1, taken=1))
    argv = ["x", "--root", str(root), "--report", "coverage.info"]
    assert coverage_groups.main(argv) == 0
    out = capsys.readouterr().out
    assert "python.coverage.core: 100.0% lines, 100.0% branches" in out
    assert "python.coverage.app: 50.0% lines, 100.0% branches" in out
    info.write_text(LCOV.format(root=root, core=0, taken="-"))
    assert coverage_groups.main(argv) == 1
    assert "python.coverage.core: 50.0% lines, 50.0% branches" in capsys.readouterr().out


def test_a_file_that_several_lcov_records_name_is_tallied_once(tmp_path: Path) -> None:
    root = project(tmp_path)
    twice = (
        "DA:9,1\nSF:src/app/b.py\nDA:1,0\nBRDA:1,0,0,-\nend_of_record\n"
        "TN:other\nSF:src/app/b.py\nDA:1,3\nDA:2,0\nBRDA:1,0,0,2\nBRDA:1,0,1,0\nend_of_record\n"
    )
    (root / "coverage.info").write_text(twice)
    tally = coverage_groups.measured(root / "coverage.info", root)["src/app/b.py"]
    assert (tally.lines, tally.lines_hit, tally.branches, tally.branches_hit) == (2, 1, 2, 1)


def test_a_line_one_lcov_record_hit_stays_hit_when_a_later_record_of_the_file_missed_it(
    tmp_path: Path,
) -> None:
    root = project(tmp_path)
    later_misses = (
        "SF:src/app/b.py\nDA:1,3\nBRDA:1,0,0,2\nend_of_record\n"
        "TN:other\nSF:src/app/b.py\nDA:1,0\nBRDA:1,0,0,0\nend_of_record\n"
    )
    (root / "coverage.info").write_text(later_misses)
    tally = coverage_groups.measured(root / "coverage.info", root)["src/app/b.py"]
    assert (tally.lines, tally.lines_hit, tally.branches, tally.branches_hit) == (1, 1, 1, 1)


def test_a_report_in_neither_format_is_red_and_not_an_unmeasured_green(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path)
    (root / "coverage.info").write_text("TN:\nend_of_record\n")
    assert coverage_groups.main(["x", "--root", str(root), "--report", "coverage.info"]) == 1
    said = "coverage.info: neither a Cobertura report nor an LCOV tracefile naming a source file"
    assert said in capsys.readouterr().out


def test_real_lcov_and_cobertura_of_one_rust_crate_tally_alike(tmp_path: Path) -> None:
    write(tmp_path, "src/lib.rs", (FIXTURES / "cargo-mutants/lib.rs").read_text())
    tallies = [
        coverage_groups.measured(FIXTURES / "cargo-llvm-cov" / name, tmp_path)["src/lib.rs"]
        for name in ("lcov.info", "cobertura.xml")
    ]
    assert [(t.lines, t.lines_hit, t.branches, t.branches_hit) for t in tallies] == [
        (21, 18, 0, 0)
    ] * 2


def test_groups_are_read_from_every_language_table() -> None:
    found = coverage_groups.groups(
        {
            "python": {"coverage": {"core": {"paths": ["a"], "absolute": True}, "bad": 3}},
            "ts": {"coverage": {"web": {"paths": "x", "line": 1, "branch": True}}},
            "ceilings": {"seconds": {"tier0": 1}},
            "name": "x",
        }
    )
    assert [(g.key, g.paths, g.absolute, g.line, g.branch) for g in found] == [
        ("python.coverage.core", ["a"], True, None, None),
        ("ts.coverage.web", [], False, 1.0, None),
    ]


def test_absolute_groups_need_full_coverage_and_no_exclusion(tmp_path: Path) -> None:
    root = project(tmp_path)
    assert coverage_groups.problems(root, [report(root)]) == [
        "python.coverage.core: branch coverage 50.0% on an absolute path, needs 100%",
        "python.coverage.app: no branch threshold recorded; `--write` records 50.0%",
    ]
    write(root, "src/core/a.py", "x = 1  # skip-marker\ny = 2\n")
    full = report(root).read_text().replace('condition-coverage="50% (1/2)"', "")
    (root / "coverage.xml").write_text(full)
    write(
        root,
        "quality/thresholds.toml",
        THRESHOLDS.replace("line = 50.0", "line = 50.0\nbranch = 50.0"),
    )
    assert coverage_groups.problems(root, [root / "coverage.xml"]) == [
        "src/core/a.py:1: a coverage exclusion on an absolute path",
    ]


def test_ratcheted_groups_compare_and_write_raises_only(tmp_path: Path) -> None:
    root = project(tmp_path)
    report(root, app_hits=0)
    assert coverage_groups.problems(root, [root / "coverage.xml"]) == [
        "python.coverage.core: branch coverage 50.0% on an absolute path, needs 100%",
        "python.coverage.app: no branch threshold recorded; `--write` records 50.0%",
    ]
    assert coverage_groups.main(["x", "--root", str(root), "--write"]) == 1
    text = (root / "quality/thresholds.toml").read_text()
    assert '[python.coverage.app]\npaths = ["src/app/**"]\nline = 50.0\nbranch = 50.0\n' in text
    assert "absolute = true\n\n[python.coverage.app]" in text, "the absolute group is untouched"
    report(root, app_hits=1)
    coverage_groups.main(["x", "--root", str(root), "--write"])
    text = (root / "quality/thresholds.toml").read_text()
    assert "line = 100.0\nbranch = 50.0\n" in text
    write(root, "quality/thresholds.toml", text.replace("line = 100.0", "line = 60.0"))
    report(root, app_hits=0)
    assert coverage_groups.problems(root, [root / "coverage.xml"])[-1] == (
        "python.coverage.app: line coverage 50.0% below the ratchet 60.0%"
    )
    coverage_groups.main(["x", "--root", str(root), "--write"])
    assert "line = 60.0" in (root / "quality/thresholds.toml").read_text(), "never lowered"


def test_a_file_in_no_group_fails_and_paths_resolve_through_sources(tmp_path: Path) -> None:
    root = project(tmp_path)
    write(root, "scripts/x.py", "x\n")
    path = report(root, extra='<class filename="scripts/x.py"><lines/></class>')
    assert (
        coverage_groups.problems(root, [path])[0]
        == "scripts/x.py: measured but in no coverage group"
    )
    assert coverage_groups.relative("/elsewhere/a.py", [], root) == "/elsewhere/a.py"
    assert coverage_groups.relative("a.py", ["/elsewhere"], root) == "a.py"
    assert coverage_groups.relative(str(root / "src/core/a.py"), [], root) == "src/core/a.py"
    assert coverage_groups.relative("src/core/a.py", [str(root)], root) == "src/core/a.py"
    assert coverage_groups.relative("src/core/a.py", [], root) == "src/core/a.py"


def test_a_report_with_several_roots_scores_each_file_where_it_lives(tmp_path: Path) -> None:
    root = project(
        tmp_path,
        THRESHOLDS.replace('["src/core/**"]', '["src/core/**", "tests/fitness/**"]'),
    )
    write(root, "tests/fitness/test_fitness.py", "x = 1\n")
    xml = (
        f"<coverage><sources><source>{root / 'src'}</source><source>{root / 'tests'}</source>"
        "</sources><packages><package><classes>"
        '<class filename="core/a.py"><lines><line number="1" hits="1"/></lines></class>'
        '<class filename="fitness/test_fitness.py"><lines><line number="1" hits="0"/></lines>'
        "</class></classes></package></packages></coverage>"
    )
    (root / "coverage.xml").write_text(xml)
    assert coverage_groups.problems(root, [root / "coverage.xml"]) == [
        "python.coverage.core: line coverage 50.0% on an absolute path, needs 100%"
    ], "the unhit fitness line counts against core, not app"
    assert coverage_groups.relative("gone.py", [str(root / "src")], root) == "src/gone.py"


def test_missing_inputs_are_reported(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert coverage_groups.main(["x", "--root", str(tmp_path)]) == 1
    assert "coverage.xml: missing" in capsys.readouterr().out
    report(tmp_path)
    assert coverage_groups.problems(tmp_path, [tmp_path / "coverage.xml"]) == [
        "quality/thresholds.toml: no [<language>.coverage.<group>] table with paths"
    ]
    assert (
        coverage_groups.main(
            ["x", "--root", str(tmp_path), "--report", str(tmp_path / "coverage.xml")]
        )
        == 1
    )


def test_tally_rates_and_exclusion_scan_skip_data_files(tmp_path: Path) -> None:
    tally = coverage_groups.Tally()
    assert tally.rate("line") == 100.0
    assert tally.rate("branch") == 100.0
    assert not tally.measured
    assert coverage_groups.Tally(files=["a"]).measured
    write(tmp_path, "a.json", "pragma: no cover\n")
    write(tmp_path, "a.py", "# ignore-next\n")
    found = coverage_groups.exclusions(tmp_path, ["a.json", "a.py", "missing.py"], ["ignore-next"])
    assert found == ["a.py:1: a coverage exclusion on an absolute path"]
    assert coverage_groups.exclusions(tmp_path, ["a.py"], []) == []


def test_raised_inserts_a_missing_key_after_the_header() -> None:
    group = coverage_groups.Group("py.coverage.app", ["x"], absolute=False, line=None, branch=10.0)
    tally = coverage_groups.Tally(lines=2, lines_hit=1, branches=4, branches_hit=1)
    text = '[py.coverage.app]\npaths = ["x"]\nbranch = 10.0\n\n[other]\nbranch = 1\n'
    assert coverage_groups.raised(text, group, tally) == (
        '[py.coverage.app]\npaths = ["x"]\nbranch = 25.0\nline = 50.0\n\n[other]\nbranch = 1\n'
    )


TWO_STACKS = """[python.coverage.app]
paths = ["backend/**"]
line = 50.0
branch = 50.0

[typescript.coverage.app]
paths = ["frontend/src/**"]
line = 50.0
branch = 50.0
"""


def cobertura(root: Path, path: str, filename: str, *, hits: int) -> Path:
    xml = (
        f"<coverage><sources><source>{root}</source></sources><packages><package><classes>"
        f'<class filename="{filename}"><lines><line number="1" hits="{hits}"/>'
        f'<line number="2" hits="1" branch="true" condition-coverage="50% (1/2)"/>'
        "</lines></class></classes></package></packages></coverage>"
    )
    write(root, path, xml)
    return root / path


def test_an_unmeasured_group_is_not_scored_and_not_written(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = tmp_path
    write(root, "quality/thresholds.toml", TWO_STACKS)
    write(root, "backend/a.py", "x = 1\ny = 2\n")
    write(root, "frontend/src/b.ts", "x\ny\n")
    backend = cobertura(root, "backend/coverage.xml", "backend/a.py", hits=1)
    assert (
        coverage_groups.main(["x", "--root", str(root), "--report", str(backend), "--write"]) == 0
    )
    out = capsys.readouterr().out
    assert "typescript.coverage.app: not measured; no file in the report falls in it" in out
    assert "python.coverage.app: 100.0% lines, 50.0% branches" in out
    text = (root / "quality/thresholds.toml").read_text()
    assert text.count("line = 100.0") == 1, "only the measured group was raised"
    assert 'paths = ["frontend/src/**"]\nline = 50.0\nbranch = 50.0\n' in text


def test_several_reports_are_tallied_together(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = tmp_path
    write(root, "quality/thresholds.toml", TWO_STACKS)
    write(root, "backend/a.py", "x = 1\ny = 2\n")
    write(root, "frontend/src/b.ts", "x\ny\n")
    backend = cobertura(root, "backend/coverage.xml", "backend/a.py", hits=1)
    frontend = cobertura(root, "frontend/cobertura-coverage.xml", "frontend/src/b.ts", hits=0)
    assert (
        coverage_groups.main(
            ["x", "--root", str(root), "--report", str(backend), "--report", str(frontend)]
        )
        == 0
    )
    out = capsys.readouterr().out
    assert "python.coverage.app: 100.0% lines, 50.0% branches" in out
    assert "typescript.coverage.app: 50.0% lines, 50.0% branches" in out
    assert "not measured" not in out
    frontend.unlink()
    assert coverage_groups.problems(root, [backend, frontend]) == [
        f"{frontend}: missing; run the suite with a Cobertura or LCOV report first"
    ]


def test_the_kinds_that_silence_the_question_are_the_bindings_to_say(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = project(tmp_path, kinds="none: the coverage tool reads no directive in the code")
    write(root, "src/core/a.py", "x = 1  # skip-marker\ny = 2\n")
    assert coverage_groups.exclusion_patterns(root) == []
    write(
        root,
        "docs/process/binding.md",
        binding("`skip`").replace("| coverage, abs", "| other, abs"),
    )
    assert coverage_groups.exclusion_patterns(root) is None
    full = report(root).read_text().replace('condition-coverage="50% (1/2)"', "")
    (root / "coverage.xml").write_text(full)
    write(
        root,
        "quality/thresholds.toml",
        THRESHOLDS.replace("line = 50.0", "line = 50.0\nbranch = 50.0"),
    )
    assert coverage_groups.problems(root, [root / "coverage.xml"]) == []
    assert "no exclusion is searched for on absolute paths" in capsys.readouterr().out


def test_the_merge_bases_table_judges_not_the_changes_own(tmp_path: Path) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": binding("`skip`")})
    branch(root, "feature/x")
    write(root, "docs/process/binding.md", binding("none: nothing silences it here"))
    commit(root, "feat(core): loosen its own judge")
    assert coverage_groups.exclusion_patterns(root) == ["skip-marker|ignore-next"]


def test_check_unrecorded_catches_missing_and_zero_line_files_in_absolute_groups(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    thresholds = THRESHOLDS.replace("line = 50.0", "line = 50.0\nbranch = 100.0")
    root = project(tmp_path, thresholds=thresholds)
    write(root, "src/core/missing.py", "z = 3\n")
    write(root, "src/core/zero.py", "q = 5\n")
    write(root, "src/core/empty.py", "   \n\t\n")
    write(root, "src/core/data.json", '{"a": 1}\n')
    (root / "src/core/blob.bin").write_bytes(b"\x00\x01\n")
    write(root, "src/app/unmeasured.py", "w = 4\n")
    xml = (
        f"<coverage><sources><source>{root}</source></sources><packages><package><classes>"
        '<class filename="src/core/a.py"><lines><line number="1" hits="1"/></lines></class>'
        '<class filename="src/core/zero.py"><lines/></class>'
        '<class filename="src/app/b.py"><lines><line number="1" hits="1"/>'
        '<line number="2" hits="0"/></lines></class>'
        "</classes></package></packages></coverage>"
    )
    (root / "coverage.xml").write_text(xml, encoding="utf-8")
    assert coverage_groups.main(["x", "--root", str(root)]) == 0
    capsys.readouterr()
    assert coverage_groups.main(["x", "--root", str(root), "--check-unrecorded"]) == 1
    out = capsys.readouterr().out
    assert "src/core/missing.py in python.coverage.core has no recorded executable lines" in out
    assert "src/core/zero.py in python.coverage.core has no recorded executable lines" in out
    for ignored in ("src/core/a.py", "empty.py", "data.json", "blob.bin", "unmeasured.py"):
        assert ignored not in out


def test_check_unrecorded_catches_zero_da_lines_and_missing_files_in_lcov(tmp_path: Path) -> None:
    thresholds = THRESHOLDS.replace("line = 50.0", "line = 50.0\nbranch = 100.0")
    root = project(tmp_path, thresholds=thresholds)
    info = root / "coverage.info"
    info.write_text(
        f"TN:\nSF:{root}/src/core/a.py\nend_of_record\nSF:src/app/b.py\nDA:1,1\nDA:2,0\n"
        "end_of_record\n",
        encoding="utf-8",
    )
    expected = (
        "src/core/a.py in python.coverage.core has no recorded executable lines in the coverage"
        " report"
    )
    assert coverage_groups.problems(root, [info]) == []
    assert coverage_groups.problems(root, [info], check_unrecorded=True) == [expected]
    info.write_text("TN:\nSF:src/app/b.py\nDA:1,1\nDA:2,0\nend_of_record\n", encoding="utf-8")
    assert coverage_groups.problems(root, [info], check_unrecorded=True) == [expected]
    stale = thresholds + '\n[typescript.coverage.dead]\npaths = ["src/gone/**"]\nabsolute = true\n'
    (root / "quality/thresholds.toml").write_text(stale, encoding="utf-8")
    assert coverage_groups.problems(root, [info], check_unrecorded=True) == [
        expected,
        "typescript.coverage.dead matches no tracked file on disk (stale absolute path)",
    ]


def test_only_restricts_judgement_and_unrecorded_checks_and_fails_closed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    thresholds = THRESHOLDS.replace("line = 50.0", "line = 50.0\nbranch = 100.0")
    root = project(tmp_path, thresholds=thresholds)
    write(root, "src/core/other.py", "u = 1\n")
    write(root, "src/core/planted.py", "p = 2\n")
    xml = (
        f"<coverage><sources><source>{root}</source></sources><packages><package><classes>"
        '<class filename="src/core/a.py"><lines><line number="1" hits="1"/></lines></class>'
        '<class filename="src/core/other.py"><lines><line number="1" hits="0"/></lines></class>'
        '<class filename="src/app/b.py"><lines><line number="1" hits="0"/></lines></class>'
        "</classes></package></packages></coverage>"
    )
    (root / "coverage.xml").write_text(xml, encoding="utf-8")

    argv = ["x", "--root", str(root), "--only", "src/core/a.py"]
    assert coverage_groups.main(argv) == 0
    assert "python.coverage.core: 100.0% lines, 100.0% branches" in capsys.readouterr().out

    assert (
        coverage_groups.main(
            ["x", "--root", str(root), "--only", "src/core/a.py", "--only", "src/core/other.py"]
        )
        == 1
    )
    assert "needs 100%" in capsys.readouterr().out

    assert (
        coverage_groups.main(
            [
                "x",
                "--root",
                str(root),
                "--check-unrecorded",
                "--only",
                "src/core/a.py",
                "--only",
                "src/core/planted.py",
            ]
        )
        == 1
    )
    out = capsys.readouterr().out
    assert "src/core/planted.py in python.coverage.core has no recorded executable lines" in out
    assert "src/core/other.py" not in out

    assert coverage_groups.main(["x", "--root", str(root), "--only", "src/core/nope.py"]) == 1
    assert "--only matched no measured file" in capsys.readouterr().out

    assert (
        coverage_groups.main(["x", "--root", str(root), "--only", "src/core/a.py", "--write"]) == 1
    )
    assert "--only cannot be used with --write" in capsys.readouterr().out


def test_check_unrecorded_honors_ignore_and_skips_declaration_only_files(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    thresholds = (
        '[rust.coverage.domain]\npaths = ["crates/kernel/**"]\nabsolute = true\n'
        '[rust.coverage.rest]\npaths = ["crates/**"]\nline = 100.0\nbranch = 100.0\n'
    )
    root = project(tmp_path, thresholds=thresholds)
    write(root, "crates/kernel/src/lib.rs", "mod math;\npub use math::add;\n")
    write(root, "crates/kernel/src/constants.rs", "pub const LIMIT: i64 = 10;\n")
    write(root, "crates/kernel/src/types.d.ts", "export type Id = string;\n")
    write(root, "crates/kernel/src/math.rs", "pub fn add(a: i64, b: i64) -> i64 { a + b }\n")
    write(root, "crates/kernel/src/math_tests.rs", "fn test_add() { assert_eq!(add(1, 2), 3); }\n")
    write(root, "crates/kernel/tests/smoke.rs", "fn smoke() {}\n")
    info = root / "coverage.info"
    info.write_text(
        f"TN:\nSF:{root}/crates/kernel/src/math.rs\nDA:1,1\nend_of_record\n",
        encoding="utf-8",
    )
    argv = [
        "x",
        "--root",
        str(root),
        "--report",
        str(info),
        "--check-unrecorded",
        "--ignore",
        "**/tests/**",
        "--ignore",
        "**/*_tests.rs",
    ]
    assert coverage_groups.main(argv) == 0
    capsys.readouterr()

    write(root, "crates/kernel/src/untested.rs", "pub fn miss() -> i64 { 1 }\n")
    assert coverage_groups.main(argv) == 1
    out = capsys.readouterr().out
    expected = (
        "crates/kernel/src/untested.rs in rust.coverage.domain has no recorded executable lines"
    )
    assert expected in out
    for skipped in ("lib.rs", "constants.rs", "types.d.ts", "math_tests.rs", "smoke.rs"):
        assert skipped not in out


def test_overlapping_reports_merge_union_coverage_without_double_counting(tmp_path: Path) -> None:
    thresholds = (
        '[python.coverage.core]\npaths = ["src/core/**"]\nabsolute = true\n'
        '[python.coverage.app]\npaths = ["src/app/**"]\nline = 100.0\nbranch = 100.0\n'
    )
    root = project(tmp_path, thresholds=thresholds)
    unit_xml = (
        f"<coverage><sources><source>{root}</source></sources><packages><package><classes>"
        '<class filename="src/core/a.py"><lines>'
        '<line number="1" hits="1"/>'
        '<line number="2" hits="0" branch="true" condition-coverage="50% (1/2)"/>'
        "</lines></class>"
        '<class filename="src/app/b.py"/>'
        "</classes></package></packages></coverage>"
    )
    integ_xml = (
        f"<coverage><sources><source>{root}</source></sources><packages><package><classes>"
        '<class filename="src/core/a.py"><lines>'
        '<line number="1" hits="0"/>'
        '<line number="2" hits="2" branch="true" condition-coverage="100% (2/2)"/>'
        "</lines></class>"
        '<class filename="src/app/b.py"><lines><line hits="1"/></lines></class>'
        "</classes></package></packages></coverage>"
    )
    r1 = root / "unit.xml"
    r2 = root / "integ.xml"
    r1.write_text(unit_xml, encoding="utf-8")
    r2.write_text(integ_xml, encoding="utf-8")
    assert coverage_groups.problems(root, [r1, r2]) == []
    tallies: dict[str, coverage_groups.Tally] = {}
    coverage_groups.measured(r1, root, tallies)
    coverage_groups.measured(r2, root, tallies)
    core = tallies["src/core/a.py"]
    assert (core.lines, core.lines_hit, core.branches, core.branches_hit) == (2, 2, 2, 2)
    app = tallies["src/app/b.py"]
    assert (app.lines, app.lines_hit) == (1, 1)

    lcov1 = root / "u.info"
    lcov2 = root / "i.info"
    lcov1.write_text(
        f"SF:{root}/src/core/a.py\nDA:1,1\nDA:2,0\nBRDA:2,0,0,1\nBRDA:2,0,1,0\nend_of_record\n",
        encoding="utf-8",
    )
    lcov2.write_text(
        f"SF:{root}/src/core/a.py\nDA:1,0\nDA:2,1\nBRDA:2,0,0,0\nBRDA:2,0,1,1\nend_of_record\n",
        encoding="utf-8",
    )
    merged: dict[str, coverage_groups.Tally] = {}
    coverage_groups.measured(lcov1, root, merged)
    coverage_groups.measured(lcov2, root, merged)
    m = merged["src/core/a.py"]
    assert (m.lines, m.lines_hit, m.branches, m.branches_hit) == (2, 2, 2, 2)


def test_check_unrecorded_skips_non_executable_ts_go_and_python_files(tmp_path: Path) -> None:
    thresholds = '[multi.coverage.core]\npaths = ["pkg/**"]\nabsolute = true\n'
    root = project(tmp_path, thresholds=thresholds)
    write(
        root,
        "pkg/types.ts",
        '/* doc */\nimport type { X } from "./x";\n'
        "export interface User {\n  id: string;\n  meta: { tags: string[] };\n}\n"
        'export type Role =\n  | "a"\n  | "b";\n'
        "declare const V: string;\n// tail\n",
    )
    write(root, "pkg/comments.js", "// nothing runnable\n/* block */\n")
    write(root, "pkg/doc.go", "/* Package pkg docs. */\n// line\npackage pkg\n")
    write(root, "pkg/comment_only.go", "// only comment\n")
    write(
        root,
        "pkg/stubs.py",
        '"""Module doc."""\nfrom __future__ import annotations\nimport typing\n'
        "from typing import TYPE_CHECKING\npass\n"
        "if TYPE_CHECKING:\n    class Foo:\n        x: int\n"
        "if typing.TYPE_CHECKING:\n    y = 1\n",
    )
    write(root, "pkg/run.ts", "export type Id = string\nexport const ok = 1;\n")
    write(root, "pkg/else_branch.py", "if TYPE_CHECKING:\n    pass\nelse:\n    x = 1\n")
    write(root, "pkg/broken.py", "def bad(:\n")
    write(root, "pkg/real.go", "package pkg\nfunc Work() int { return 1 }\n")
    write(root, "pkg/other.rb", "puts 1\n")
    info = root / "coverage.info"
    info.write_text(
        f"SF:{root}/pkg/run.ts\nDA:2,1\nend_of_record\n"
        f"SF:{root}/pkg/else_branch.py\nDA:4,1\nend_of_record\n"
        f"SF:{root}/pkg/broken.py\nDA:1,1\nend_of_record\n"
        f"SF:{root}/pkg/real.go\nDA:2,1\nend_of_record\n"
        f"SF:{root}/pkg/other.rb\nDA:1,1\nend_of_record\n",
        encoding="utf-8",
    )
    assert coverage_groups.problems(root, [info], check_unrecorded=True) == []
    write(root, "pkg/missed.ts", "export const missed = 2;\n")
    faults = coverage_groups.problems(root, [info], check_unrecorded=True)
    expected = (
        "pkg/missed.ts in multi.coverage.core has no recorded executable lines in the coverage"
        " report"
    )
    assert faults == [expected]
