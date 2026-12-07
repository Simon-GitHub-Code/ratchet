from __future__ import annotations

import shutil
from typing import TYPE_CHECKING

import conformance
import off_ci
import project_bite
from tests.repos import git
from tests.support import PLUGIN_ROOT

if TYPE_CHECKING:
    from pathlib import Path

SKILLS = PLUGIN_ROOT / "skills"
VALID_ROW = (
    "| scale | `just bench` | 100k-row uploads require release builds on dedicated hardware"
    " | excluded from cargo-nextest via #[ignore] |"
)
RUNNER_PLACEHOLDER = (
    "- Benchmark runner: <dedicated hardware runner if `perf` or `load` runs in tier 2,"
    " or `none: <reason>`; leave this placeholder while `perf` and `load` stay in"
    " `## Off-CI suites`>"
)


def init_git(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    git(root, "config", "user.name", "test")
    git(root, "config", "user.email", "test@example.invalid")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "chore(init): seed")


def make_repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    shutil.copytree(SKILLS / "init/templates", root, symlinks=True)
    shutil.copytree(SKILLS / "adopt/templates", root, symlinks=True, dirs_exist_ok=True)
    conformance.fill_placeholders(root)
    init_git(root)
    return root


def test_parse_missing_section_table_and_empty_rows() -> None:
    assert off_ci.parse(None) == (None, ["has no '## Off-CI suites' section"])
    assert off_ci.parse("# Binding\n") == (None, ["has no '## Off-CI suites' section"])
    missing_table = "## Off-CI suites\n\nNothing here.\n"
    expected_cols = "Suite | Entry point | Why off-CI | Excluded from CI by"
    assert off_ci.parse(missing_table) == (
        None,
        [f"'## Off-CI suites' lacks its table with the columns {expected_cols}"],
    )
    empty_table = (
        "## Off-CI suites\n\n"
        "| Suite | Entry point | Why off-CI | Excluded from CI by |\n"
        "| --- | --- | --- | --- |\n"
    )
    suites, problems = off_ci.parse(empty_table)
    assert suites is None
    assert "table has no rows" in problems[0]


def test_parse_valid_none_and_validation_errors() -> None:
    none_binding = (
        "## Off-CI suites\n\n"
        "| Suite | Entry point | Why off-CI | Excluded from CI by |\n"
        "| --- | --- | --- | --- |\n"
        "| none: this repository has no off-CI workloads | none | none | none |\n"
    )
    assert off_ci.parse(none_binding) == ([], [])

    short_none = none_binding.replace("this repository has no off-CI workloads", "short")
    assert off_ci.parse(short_none) == (
        None,
        ["an Off-CI suites row says none with no reason: say why"],
    )

    placeholder = (
        "## Off-CI suites\n\n"
        "| Suite | Entry point | Why off-CI | Excluded from CI by |\n"
        "| --- | --- | --- | --- |\n"
        "| <suite name> | <`just <recipe>`> | <why> | <excluded> |\n"
    )
    assert off_ci.parse(placeholder) == (
        None,
        ["the Off-CI suites table still has the template's placeholder row"],
    )

    valid_binding = (
        "## Off-CI suites\n\n"
        "| Suite | Entry point | Why off-CI | Excluded from CI by |\n"
        "| --- | --- | --- | --- |\n"
        f"{VALID_ROW}\n"
    )
    suites, problems = off_ci.parse(valid_binding)
    assert problems == []
    assert suites == [
        off_ci.Suite(
            name="scale",
            command="just bench",
            recipe="bench",
            why="100k-row uploads require release builds on dedicated hardware",
            excluded_by="excluded from cargo-nextest via #[ignore]",
        )
    ]


def test_parse_row_edge_errors() -> None:
    header = (
        "## Off-CI suites\n\n"
        "| Suite | Entry point | Why off-CI | Excluded from CI by |\n"
        "| --- | --- | --- | --- |\n"
    )
    dup_name = (
        f"{VALID_ROW}\n"
        "| scale | `just other` | long enough reason here | excluded via ignore flag |"
    )
    dup_recipe = (
        f"{VALID_ROW}\n"
        "| scale2 | `just bench` | long enough reason here | excluded via ignore flag |"
    )
    cases = [
        (
            "|   | `just bench` | long enough reason here | excluded via ignore flag |",
            "empty Suite",
        ),
        (dup_name, "more than once"),
        (
            "| scale | `pytest bench` | long enough reason here | excluded via ignore flag |",
            "backticked `just <recipe>`",
        ),
        (dup_recipe, "recipe `bench` more than once"),
        ("| scale | `just bench` | too short | excluded via ignore flag |", "Why off-CI"),
        (
            "| scale | `just bench` | long enough reason here | short |",
            "Excluded from CI by",
        ),
    ]
    for rows, expected in cases:
        suites, problems = off_ci.parse(header + rows + "\n")
        assert suites is None
        assert any(expected in problem for problem in problems), (rows, problems)


def test_benchmark_runner_and_workflow_invokes() -> None:
    assert off_ci.benchmark_runner("## Speed\n- Shards: 1\n") is None
    assert off_ci.benchmark_runner("## Speed\n- Benchmark runner: <placeholder>\n") is None
    assert (
        off_ci.benchmark_runner("## Speed\n- Benchmark runner: none: shared runners only\n") is None
    )
    assert off_ci.benchmark_runner("## Speed\n- Benchmark runner: dedicated-4vcpu\n") == (
        "dedicated-4vcpu"
    )
    assert off_ci.benchmark_runner_problems("## Speed\n- Benchmark runner: dedicated-4vcpu\n") == []
    assert (
        off_ci.benchmark_runner_problems(
            "## Speed\n- Benchmark runner: none: shared 2-vCPU CI runners only\n"
        )
        == []
    )
    assert off_ci.benchmark_runner_problems("## Speed\n- Benchmark runner: none\n")
    assert off_ci.benchmark_runner_problems("## Speed\n- Benchmark runner: none: short\n")

    assert off_ci.workflow_invokes("run: just bench\n", "bench")
    assert off_ci.workflow_invokes("run: just ci-job bench\n", "bench")
    assert not off_ci.workflow_invokes("run: just benchmark\n", "bench")


def test_conformance_catches_all_off_ci_violations(tmp_path: Path) -> None:
    root = make_repo(tmp_path)
    binding = root / conformance.BINDING_PATH
    justfile = root / "justfile"
    ci_yml = root / ".github/workflows/ci.yml"

    binding.write_text(
        binding.read_text(encoding="utf-8").replace(conformance.SELF_TEST_OFF_CI, VALID_ROW),
        encoding="utf-8",
    )
    missing_recipe_msgs = [f.problem for f in conformance.check_off_ci_suites(root)]
    assert any("recipe `bench` is not defined" in m for m in missing_recipe_msgs)

    justfile.write_text(
        justfile.read_text(encoding="utf-8") + "\nbench:\n    true\n", encoding="utf-8"
    )
    assert list(conformance.check_off_ci_suites(root)) == []

    ci_yml.write_text(
        ci_yml.read_text(encoding="utf-8") + "\n      - run: just bench\n", encoding="utf-8"
    )
    wf_msgs = [f.problem for f in conformance.check_off_ci_suites(root)]
    assert any("invokes off-CI suite 'scale'" in m for m in wf_msgs)

    ci_yml.write_text(
        ci_yml.read_text(encoding="utf-8").replace("\n      - run: just bench\n", ""),
        encoding="utf-8",
    )
    justfile.write_text(
        justfile.read_text(encoding="utf-8").replace(
            "tier2: plugin-pin", "tier2: plugin-pin bench"
        ),
        encoding="utf-8",
    )
    reached_msgs = [f.problem for f in conformance.check_off_ci_suites(root)]
    assert any("must not be reached by CI tier `tier2`" in m for m in reached_msgs)

    justfile.write_text(
        justfile.read_text(encoding="utf-8").replace(
            "tier2: plugin-pin bench", "tier2: plugin-pin"
        ),
        encoding="utf-8",
    )
    binding.write_text(
        binding.read_text(encoding="utf-8").replace(
            RUNNER_PLACEHOLDER, "- Benchmark runner: none: short"
        ),
        encoding="utf-8",
    )
    runner_msgs = [f.problem for f in conformance.check_off_ci_suites(root)]
    assert any("says `none` with no reason" in m for m in runner_msgs)


def test_conformance_off_ci_missing_binding_or_justfile(tmp_path: Path) -> None:
    empty = tmp_path / "empty"
    empty.mkdir()
    assert list(conformance.check_off_ci_suites(empty)) == []

    root = make_repo(tmp_path)
    (root / conformance.BINDING_PATH).write_text(
        (root / conformance.BINDING_PATH)
        .read_text(encoding="utf-8")
        .replace(conformance.SELF_TEST_OFF_CI, VALID_ROW),
        encoding="utf-8",
    )
    (root / "justfile").unlink()
    (root / ".github/workflows/ci.yml").unlink()
    assert list(conformance.check_off_ci_suites(root)) == []


def test_conformance_allows_tier2_perf_with_dedicated_runner(tmp_path: Path) -> None:
    root = make_repo(tmp_path)
    binding = root / conformance.BINDING_PATH
    text = binding.read_text(encoding="utf-8")
    text = text.replace(
        "| performance budget | a tool | off-ci |",
        "| performance budget | a tool | 2 |",
    )
    text = text.replace(RUNNER_PLACEHOLDER, "- Benchmark runner: self-hosted-4vcpu-baremetal")
    binding.write_text(text, encoding="utf-8")
    assert list(conformance.check_off_ci_suites(root)) == []


def test_project_bite_skips_off_ci_on_bite_all_but_runs_on_gate_flag(tmp_path: Path) -> None:
    root = tmp_path / "bite-off-ci"
    root.mkdir()
    (root / "docs/process").mkdir(parents=True)
    (root / "quality").mkdir()
    (root / "src").mkdir()
    (root / "src/app.py").write_text("x = 1\n", encoding="utf-8")
    (root / "benches").mkdir()
    (root / "benches/scale.py").write_text("x = 1\n", encoding="utf-8")
    (root / "docs/process/binding.md").write_text(
        "# Binding\n\n## Gates\n\n"
        "- Application types: cli\n"
        "- Life events: none\n\n"
        "| Question | Tool | Tier | Threshold source | Entry point |\n"
        "| --- | --- | --- | --- | --- |\n"
        "| format | tool | 0 | | `python3 check_fmt.py` |\n"
        "| performance budget | tool | off-ci | | `python3 check_perf.py` |\n",
        encoding="utf-8",
    )
    (root / "check_fmt.py").write_text(
        "import pathlib, sys\n"
        "bad = 'BAD' in pathlib.Path('src/app.py').read_text(encoding='utf-8')\n"
        "sys.exit(1 if bad else 0)\n",
        encoding="utf-8",
    )
    (root / "check_perf.py").write_text(
        "import pathlib, sys\n"
        "bench = pathlib.Path('benches/scale.py')\n"
        "if not bench.exists():\n"
        "    print('empty'); sys.exit(1)\n"
        "if 'SLOW' in bench.read_text(encoding='utf-8'):\n"
        "    print('slow'); sys.exit(1)\n"
        "sys.exit(0)\n",
        encoding="utf-8",
    )
    (root / "quality/bites.toml").write_text(
        '[[bite]]\ngate = "check_fmt.py"\nname = "bad fmt"\n'
        'write = { path = "src/app.py", content = "BAD\\n" }\n'
        'expect = "bad"\n\n'
        '[[bite]]\ngate = "check_perf.py"\nname = "slow perf"\n'
        'write = { path = "benches/scale.py", content = "SLOW\\n" }\n'
        'expect = "slow"\n\n'
        '[[bite]]\ngate = "check_perf.py"\nname = "nothing to run"\n'
        'remove = ["benches/**"]\n'
        'expect = "empty"\n',
        encoding="utf-8",
    )
    init_git(root)

    rows = project_bite.gate_rows((root / "docs/process/binding.md").read_text(encoding="utf-8"))
    assert [row.gate for row in project_bite.ci_gates(rows)] == ["check_fmt.py"]
    assert project_bite.main(["project_bite.py", "--root", str(root), "--shard-check", "2"]) == 0
    assert (
        project_bite.main(["project_bite.py", "--root", str(root), "--gate", "check_perf.py"]) == 0
    )
