import json
import shutil
import subprocess
from pathlib import Path

import pytest

import conformance
import gatelib
import justfile_text
import markdown_text
import owed
import plugin_pin
import project_bite
import suites
import triggers
import upgrade
from tests import adopted
from tests.repos import branch, commit, git, repository
from tests.test_conformance import BINDING, pristine, replace
from tests.test_owed import merged_upgrade

JUSTFILE = "justfile"
CI = ".github/workflows/ci.yml"
DEEP = ".github/workflows/deep.yml"
OVER = " --over report"
OLD_OVER = ' --over "$OVER"'
OVER_LINES = "  OVER: ${{ github.event_name == 'pull_request' && 'report' || 'block' }}\n"
FLAG_ROW = "| flag | `flags.toml` | `^\\[\\[flag\\]\\]` |"
FLAG = (
    '[[flag]]\nkey = "{}"\nowner = "the owner"\ndefault = false\nremove-by = 2099-01-01\n'
    'reason = "a behaviour that ships off until it is ready"\n'
)


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    shutil.copytree(pristine(), tmp_path / "repo", symlinks=True)
    return tmp_path / "repo"


def settle(root: Path) -> list[conformance.Finding]:
    return upgrade.converge(root, {}).left


def text(root: Path, path: str) -> str:
    return (root / path).read_text(encoding="utf-8")


def test_a_budget_call_an_older_template_wrote_gains_the_flags_the_template_passes(
    repo: Path,
) -> None:
    replace(CI, ' -- just ci-job "', ' -- just "')(repo)
    before = {path: text(repo, path) for path in (CI, DEEP)}
    replace(CI, f" --tier tier1{OVER} --report", " --report")(repo)
    replace(CI, f"{OVER} --report", " --report")(repo)
    replace(DEEP, " --tier tier2 --report", " --report")(repo)
    found = conformance.findings(repo)
    assert {(f.path, type(f.fix)) for f in found} == {
        (CI, conformance.Auto),
        (DEEP, conformance.Auto),
    }
    assert len(found) == 3, "ci.yml lacks --over report and --tier, deep.yml --tier"
    assert settle(repo) == []
    assert {path: text(repo, path) for path in (CI, DEEP)} == before

    replace(CI, "  RATCHET_RUN:", f"{OVER_LINES}  RATCHET_RUN:")(repo)
    replace(CI, OVER, OLD_OVER)(repo)
    assert [f.path for f in conformance.findings(repo)] == [CI]
    assert settle(repo) == []
    assert text(repo, CI) == before[CI]

    replace(CI, f"tier0{OVER}", f"tier0{OLD_OVER}")(repo)
    assert [f.path for f in conformance.findings(repo)] == [CI]
    assert settle(repo) == []
    assert text(repo, CI) == before[CI]


def test_a_budget_call_the_project_wrote_itself_is_left_for_an_agent(repo: Path) -> None:
    replace(CI, f"tier0{OVER} --report", "tier0 --quiet --report")(repo)
    replace(CI, f"{OVER} --report", " --report")(repo)
    written = text(repo, CI)
    [found] = settle(repo)
    assert found.path == CI
    assert "('--over report' absent)" in found.problem
    assert isinstance(found.fix, conformance.Agent)
    assert text(repo, CI) == written


def test_a_budget_job_cache_gains_the_timing_log_path_and_leaves_custom_cache_to_agent(
    repo: Path,
) -> None:
    before_ci, before_deep = text(repo, CI), text(repo, DEEP)
    replace(CI, "            .ratchet/timing.jsonl\n", "")(repo)
    replace(DEEP, "            .ratchet/timing.jsonl\n", "")(repo)
    assert settle(repo) == []
    assert text(repo, CI) == before_ci
    assert text(repo, DEEP) == before_deep

    (repo / DEEP).write_text(
        before_deep.replace("            .ratchet/timing.jsonl\n", "", 1), encoding="utf-8"
    )
    assert settle(repo) == []
    assert text(repo, DEEP) == before_deep

    replace(
        DEEP,
        "          path: |\n            .cache\n            .ratchet/timing.jsonl\n",
        "          path: .cache\n",
    )(repo)
    assert settle(repo) == []
    assert ".ratchet/timing.jsonl" in text(repo, DEEP)

    replace(DEEP, "            .ratchet/timing.jsonl\n", "")(repo)
    replace(DEEP, "          path: |\n            .cache\n", "          path: [~/.cache]\n")(repo)
    left = settle(repo)
    assert len(left) == 1
    assert left[0].path == DEEP
    assert isinstance(left[0].fix, conformance.Agent)


def test_a_missing_shard_count_is_the_day_one_count_and_a_bad_one_is_an_agent_s(
    repo: Path,
) -> None:
    replace(BINDING, "- Shards: 1\n", "")(repo)
    assert settle(repo) == []
    assert "\n- Shards: 1\n" in markdown_text.section(text(repo, BINDING), "## Speed")
    replace(BINDING, "- Shards: 1\n", "- Shards: two\n")(repo)
    [found] = settle(repo)
    assert found.problem.startswith("the Speed section needs '- Shards: N'")
    assert isinstance(found.fix, conformance.Agent)


def test_a_speed_section_that_lists_nothing_gains_the_shard_count_below_its_text(
    repo: Path,
) -> None:
    speed = markdown_text.section(text(repo, BINDING), "## Speed")
    listed = "".join(line + "\n" for line in speed.splitlines() if line.startswith("- "))
    replace(BINDING, listed, "")(repo)
    shards = next(f for f in conformance.findings(repo) if "'- Shards: N'" in f.problem)
    assert isinstance(shards.fix, conformance.Auto)
    after = shards.fix.want(text(repo, BINDING))
    assert "\n\n- Shards: 1\n" in markdown_text.section(after, "## Speed")
    assert conformance.with_shards(None) == ""
    assert conformance.with_shards(after) == after


THRESHOLDS = "quality/thresholds.toml"
LIVE_CEILING = "[ceilings.change]\ndecision_points = 100\narchitecture_parts = 4\n"
COMMENTED_CEILING = "# [ceilings.change]\n# decision_points = 100\n# architecture_parts = 4\n"
OLDER_CEILING = "[ceilings.change]\nfiles = 40\nlines = 1500\n"


def test_a_binding_without_a_tests_section_gains_the_templates_beside_its_neighbours(
    repo: Path,
) -> None:
    replace(BINDING, "\n## Tests\n", "\n## Trials\n")(repo)
    assert any("has no '## Tests' section" in f.problem for f in conformance.findings(repo))
    assert [f.problem for f in settle(repo)] == [suites.PLACEHOLDER]
    after = text(repo, BINDING)
    assert markdown_text.has_section(after, "## Tests")
    assert after.index("## Absolute paths") < after.index("## Tests") < after.index("## Trials")


def test_a_binding_that_has_a_tests_section_is_not_asked_for_one(repo: Path) -> None:
    assert not any("## Tests" in f.problem for f in conformance.findings(repo))


def test_a_change_ceiling_that_is_only_a_comment_becomes_the_method_s_live_one(repo: Path) -> None:
    replace(THRESHOLDS, LIVE_CEILING, COMMENTED_CEILING)(repo)
    [found] = [f for f in conformance.findings(repo) if "ceilings.change" in f.problem]
    assert isinstance(found.fix, conformance.Auto)
    assert settle(repo) == []
    assert LIVE_CEILING in text(repo, THRESHOLDS)
    assert COMMENTED_CEILING not in text(repo, THRESHOLDS)


def test_a_thresholds_file_with_no_change_ceiling_gains_the_method_s_below_its_text(
    repo: Path,
) -> None:
    replace(THRESHOLDS, LIVE_CEILING, "[ceilings.seconds]\ntier0 = 60\nbite-all = 600\n")(repo)
    before = text(repo, THRESHOLDS).rstrip()
    assert settle(repo) == []
    assert text(repo, THRESHOLDS) == f"{before}\n\n{LIVE_CEILING}"


def test_a_change_ceiling_the_project_set_is_left_as_it_is(repo: Path) -> None:
    own = "[ceilings.change]\nproduct_files = 10\nproduct_lines = 300\ntest_lines = 900\n"
    replace(THRESHOLDS, LIVE_CEILING, own)(repo)
    assert not any("ceilings.change" in f.problem for f in conformance.findings(repo))


def test_the_older_change_ceiling_moves_to_product_keys_at_the_same_values(repo: Path) -> None:
    replace(THRESHOLDS, LIVE_CEILING, "[ceilings.change]\nfiles = 12\nlines = 700\n")(repo)
    [found] = [f for f in conformance.findings(repo) if "ceilings.change" in f.problem]
    assert isinstance(found.fix, conformance.Auto)
    assert settle(repo) == []
    assert "[ceilings.change]\nproduct_files = 12\nproduct_lines = 700\ntest_lines = 10000\n" in (
        text(repo, THRESHOLDS)
    )


def test_a_binding_without_test_paths_gains_the_templates_section(repo: Path) -> None:
    replace(BINDING, "\n## Test paths\n", "\n## Tested at\n")(repo)
    assert any("has no '## Test paths' section" in f.problem for f in conformance.findings(repo))
    left = settle(repo)
    assert any("'- Tests:' is still the template's" in f.problem for f in left), (
        "which paths are tests is the project's to say, so the upgrade leaves it to an agent"
    )


def test_a_test_paths_section_that_says_none_with_no_reason_is_red(repo: Path) -> None:
    replace(BINDING, "- Tests: `tests/**`", "- Tests: none: no")(repo)
    assert any("needs the reason" in f.problem for f in conformance.findings(repo))


def test_a_thresholds_file_the_ceiling_cannot_be_added_to_is_not_rewritten() -> None:
    assert conformance.with_change_ceiling(None) == LIVE_CEILING
    taken = "ceilings = 3\n"
    assert conformance.with_change_ceiling(taken) == taken


def test_a_missing_triggers_section_is_written_with_the_row_every_stack_writes_alike(
    repo: Path,
) -> None:
    replace(BINDING, "## Triggers\n", "## Hunches\n")(repo)
    left = settle(repo)
    kinds, problems = triggers.parse(text(repo, BINDING))
    assert problems == []
    assert set(kinds) == {"flag"}
    assert FLAG_ROW in text(repo, BINDING)
    written = markdown_text.table(text(repo, BINDING), "## Triggers")
    assert written is not None
    assert written.padded, "a Markdown formatter pads a table this narrow"
    assert left
    assert all("the Triggers table has no row for kind" in f.problem for f in left), left
    assert all(isinstance(f.fix, conformance.Agent) for f in left)


def test_a_row_whose_kind_the_triggers_table_cannot_count_is_never_written_later(
    repo: Path,
) -> None:
    replace(BINDING, "| flag | none: the self-test has none | |\n", "")(repo)
    row = next(
        line for line in text(repo, BINDING).splitlines() if line.startswith("| changed flags")
    )
    replace(BINDING, row + "\n", "")(repo)
    left = settle(repo)
    dropped = next(f for f in left if "no 'changed flags off and on' row" in f.problem)
    assert isinstance(dropped.fix, conformance.Agent)
    assert "the Triggers table has no row for 'flag'" in dropped.fix.then[0]
    assert "changed flags off and on" in conformance.not_running(repo, left)


def test_a_later_row_of_a_kind_the_table_lacks_is_named_as_not_running(repo: Path) -> None:
    replace(BINDING, "| flag | none: the self-test has none | |\n", "")(repo)
    row = next(
        line for line in text(repo, BINDING).splitlines() if line.startswith("| changed flags")
    )
    cells = row.split("|")
    cells[2] = " later: code:flag "
    replace(BINDING, row, "|".join(cells))(repo)
    assert conformance.not_running(repo, []) == ["changed flags off and on"]


def gate_row(root: Path, question: str) -> str:
    lines = text(root, BINDING).splitlines()
    return next(
        line for line in lines if line.startswith("|") and line.split("|")[1].strip() == question
    )


@pytest.mark.parametrize("layout", ["padded", "as written"])
def test_a_row_waiting_on_a_trigger_its_question_lost_waits_on_the_new_one(
    repo: Path, layout: str
) -> None:
    padded = layout == "padded"
    row = gate_row(repo, "symbolic checking")
    cells = row.split("|")
    cells[2] = " later: code:formal-model "
    replace(BINDING, row, "|".join(cells))(repo)
    if padded:
        formatted = markdown_text.padded(text(repo, BINDING), "## Gates")
        (repo / BINDING).write_text(formatted, encoding="utf-8")
    before = {line for line in text(repo, BINDING).splitlines() if "symbolic" not in line}
    left = settle(repo)
    after = gate_row(repo, "symbolic checking")
    assert after.split("|")[2].strip() == "later: code:untrusted-input"
    assert not [f for f in left if "symbolic checking" in f.problem], left
    written = markdown_text.table(text(repo, BINDING), "## Gates")
    assert written is not None
    assert written.padded == padded
    if not padded:
        assert {line for line in text(repo, BINDING).splitlines() if "symbolic" not in line} == (
            before
        )


def test_an_operability_row_of_the_plugin_s_own_gate_is_bound_and_another_is_an_agent_s(
    repo: Path,
) -> None:
    for question in ("feature flags declared", "secrets"):
        row = next(
            line for line in text(repo, BINDING).splitlines() if line.startswith(f"| {question} |")
        )
        replace(BINDING, row + "\n", "")(repo)
    left = next(f for f in settle(repo) if f.rule == "operability")
    assert left.problem == "the Gates table has no 'secrets' row"
    assert left.stops == "secrets"
    assert "| feature flags declared | `ratchet` plugin `ratchet gate flags` | 0 |" in text(
        repo, BINDING
    )


def test_a_gate_the_plugin_ships_that_no_tier_runs_is_listed_where_the_tier_reads_its_gates(
    repo: Path,
) -> None:
    replace(JUSTFILE, " conformance triggers incidents ", " conformance triggers ")(repo)
    assert settle(repo) == []
    listed = next(
        line for line in text(repo, JUSTFILE).splitlines() if line.startswith("tier1_gates")
    )
    assert " incidents" in listed


def test_a_gate_the_plugin_ships_that_no_tier_runs_is_named_and_left_when_the_tier_lists_its_own(
    repo: Path,
) -> None:
    gates = next(
        line for line in text(repo, JUSTFILE).splitlines() if line.startswith("tier1_gates :=")
    )
    own = justfile_text.STRING.search(gates).group(0).strip('"').replace(" incidents", "")
    replace(
        JUSTFILE,
        "{{parallel}} {{serial1}} -- {{tier1_gates}}",
        f"{{{{parallel}}}} {{{{serial1}}}} -- {own}",
    )(repo)
    [found] = [f for f in settle(repo) if f.stops == "incidents tighten a gate"]
    assert found.problem.startswith(
        "no tier runs `incidents`, which the binding binds to 'incidents tighten a gate' at tier 1"
    )
    assert found.stops == "incidents tighten a gate"
    assert isinstance(found.fix, conformance.Agent)
    assert found.fix.start == conformance.template_definition("incidents")


def tiers_by_name(root: Path) -> str:
    justfile = text(root, JUSTFILE)
    gates = justfile_text.STRING.search(
        next(line for line in justfile.splitlines() if line.startswith("tier0_tree_gates :="))
    )
    assert gates is not None
    names = gates.group(1)
    for tier, listed in (("tier0", "tier0-tree commits"), ("tier0-tree", names)):
        variable = tier.replace("-", "_") + "_gates"
        old = f"{tier}: plugin-pin\n    {{{{parallel}}}} {{{{serial0}}}} -- {{{{{variable}}}}}\n"
        assert old in justfile, tier
        justfile = justfile.replace(old, f"{tier}: plugin-pin {listed}\n")
    (root / JUSTFILE).write_text(justfile, encoding="utf-8")
    return names


def test_a_tier_that_names_its_gates_runs_the_one_it_lacks_from_the_template_s_recipe(
    repo: Path,
) -> None:
    names = tiers_by_name(repo)
    without = names.replace("flags ", "")
    replace(
        JUSTFILE, f"tier0-tree: plugin-pin {names}", f"tier0-tree: plugin-pin {without} # fast"
    )(repo)
    template = conformance.template_file(JUSTFILE)
    flags = "\n".join(justfile_text.definition(template, "flags"))
    replace(JUSTFILE, flags + "\n", "")(repo)
    assert settle(repo) == []
    after = text(repo, JUSTFILE)
    assert f"tier0-tree: plugin-pin {without} flags # fast\n" in after
    assert flags in after
    assert "flags" in justfile_text.reaches(after, "tier0")


def test_a_template_recipe_that_cannot_be_copied_leaves_the_gate_to_an_agent(
    repo: Path,
) -> None:
    names = tiers_by_name(repo)
    replace(JUSTFILE, f"plugin-pin {names}", f"plugin-pin {names.replace('flags ', '')}")(repo)
    template = conformance.template_file(JUSTFILE)
    flags = "\n".join(justfile_text.definition(template, "flags"))
    replace(JUSTFILE, flags + "\n", "")(repo)
    replace(JUSTFILE, "plugin_choice := ", "the_choice := ")(repo)
    replace(JUSTFILE, "ratchet_cli := ", "the_cli := ")(repo)
    found = conformance.findings(repo)
    unrun = next(f for f in found if f.problem.startswith("no tier runs `flags`"))
    assert isinstance(unrun.fix, conformance.Agent)
    assert unrun.fix.then == ("it needs `ratchet_cli`, which the justfile does not define",)
    assert unrun.problem.endswith("run it in `tier0-tree`")


def test_a_tier_list_is_written_from_a_tier_that_names_its_gates_and_holds_each_gate_added(
    repo: Path,
) -> None:
    replace(
        JUSTFILE,
        "tier1: plugin-pin\n    {{parallel}} {{serial1}} -- {{tier1_gates}}\n",
        "tier1: plugin-pin test conformance\n",
    )(repo)
    justfile = text(repo, JUSTFILE)
    gates = next(line for line in justfile.splitlines() if line.startswith("tier1_gates := "))
    (repo / JUSTFILE).write_text(justfile.replace(gates + "\n", ""), encoding="utf-8")
    left = settle(repo)
    after = text(repo, JUSTFILE)
    listed = justfile_text.listed(after, "tier1_gates")
    assert {
        "test",
        "conformance",
        "triggers",
        "incidents",
        "guard-diff",
        "settings-check",
    } <= listed
    assert listed == set(justfile_text.dependencies(after, "tier1") or ()) - {"plugin-pin"}
    assert not [f for f in left if f.problem.startswith("no tier runs")]


def test_a_missing_list_of_gates_to_shard_starts_empty(repo: Path) -> None:
    justfile = text(repo, JUSTFILE)
    sharded = next(line for line in justfile.splitlines() if line.startswith("tier1_sharded := "))
    (repo / JUSTFILE).write_text(justfile.replace(sharded + "\n", ""), encoding="utf-8")
    [found] = conformance.findings(repo)
    assert isinstance(found.fix, conformance.Auto)
    assert settle(repo) == []
    assert 'tier1_sharded := ""' in text(repo, JUSTFILE)


MINIMAL = (
    "\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n"
    "| --- | --- | --- | --- | --- |\n"
    + "".join(
        conformance.template_gate_row(question) + "\n"
        for question in ("method conformance", "incidents tighten a gate", "load smoke")
    )
)
MATRIX = "jobs:\n  tier1:\n    strategy:\n      matrix:\n        "
ONE_LINE = "jobs:\n  tier1:\n    strategy:\n      matrix:\n        gate: [test, conformance]\n"
LAID_OUT = (
    "jobs:\n  tier0:\n    x: 1\n  tier1:\n    strategy:\n      matrix:\n        gate:\n"
    "          [\n            test,\n            conformance\n          ]\n    steps: []\n"
)


@pytest.mark.parametrize(
    ("workflow", "after"),
    [
        (ONE_LINE, ONE_LINE.replace("conformance]", "conformance, incidents]")),
        (LAID_OUT, LAID_OUT.replace("conformance\n", "conformance,\n            incidents,\n")),
        (
            ONE_LINE.replace("[test, conformance]", "[]"),
            ONE_LINE.replace("[test, conformance]", "[conformance, incidents]"),
        ),
        (
            LAID_OUT.replace("            test,\n            conformance\n", ""),
            LAID_OUT.replace("            test,\n", "").replace(
                "conformance\n", "conformance,\n            incidents,\n"
            ),
        ),
    ],
)
def test_a_tier1_job_that_lists_its_gates_gains_a_gate_the_plugin_ships(
    tmp_path: Path, workflow: str, after: str
) -> None:
    (tmp_path / ".github/workflows").mkdir(parents=True)
    (tmp_path / CI).write_text(workflow, encoding="utf-8")
    found = list(conformance.ci_unrun(tmp_path, MINIMAL))
    assert found[-1].problem.startswith(
        "the tier1 job lists the gates it runs and not `incidents`, which the binding binds to"
        " 'incidents tighten a gate' at tier 1, so CI never runs that gate"
    )
    assert [f.stops for f in found][-1] == "incidents tighten a gate"
    done = workflow
    for finding in found:
        assert isinstance(finding.fix, conformance.Edit)
        done = finding.fix.want(done)
    assert done == after
    assert all(
        isinstance(finding.fix, conformance.Edit) and finding.fix.want(after) == after
        for finding in found
    )


@pytest.mark.parametrize(
    "workflow",
    [
        "jobs:\n  tier0:\n    x: 1\n",
        "jobs:\n  tier1:\n    runs-on: ubuntu-latest\n",
        "jobs:\n  tier1:\n    strategy:\n      matrix:\n        gate: ${{ fromJSON(x) }}\n",
        "jobs:\n  tier1:\n    strategy:\n      matrix:\n        gate: [test, 'a b']\n",
        "jobs:\n  tier1:\n    strategy:\n      matrix:\n        gate:\n          - test\n",
        "jobs:\n  tier1:\n    strategy:\n      matrix:\n        gate:\n",
        f"{MATRIX}gate:\n          [\n            test,\n",
        f"{MATRIX}gate:\n          [\n  'a b',\n  ]\n",
    ],
)
def test_a_tier1_job_whose_gates_are_not_a_plain_list_is_not_judged(
    tmp_path: Path, workflow: str
) -> None:
    (tmp_path / ".github/workflows").mkdir(parents=True)
    (tmp_path / CI).write_text(workflow, encoding="utf-8")
    assert list(conformance.ci_unrun(tmp_path, MINIMAL)) == []
    assert conformance.with_matrix_gate("tier1", "incidents")(workflow) == workflow


def test_the_justfile_reading_follows_lists_calls_and_the_names_a_recipe_lacks() -> None:
    justfile = (
        'base := "a b"\nmore := base + " c" + loop\nloop := more\n\n'
        "tier: x\n    {{runner}} -- {{more}}\n    just y\n\n"
        "x:\n    echo x\n\ny: z\n\nz:\n    echo z {{param}}\n\n"
        "bare: x z # quick\n\nlate: && x\n"
    )
    assert justfile_text.listed(justfile, "more") == {"a", "b", "c"}
    assert justfile_text.listed(justfile, "absent") == set()
    assert {"x", "y", "z", "a", "b", "c"} <= justfile_text.reaches(justfile, "tier")
    assert justfile_text.undefined(justfile, "tier") == ["runner"]
    assert justfile_text.undefined(justfile, "z") == ["param"]
    assert justfile_text.undefined(justfile, "absent") == []
    assert justfile_text.dependencies(justfile, "bare") == ("x", "z")
    assert justfile_text.dependencies(justfile, "tier") is None
    assert justfile_text.dependencies(justfile, "late") is None
    assert justfile_text.dependencies(justfile, "absent") is None
    added = justfile_text.with_dependency("bare", "y")(justfile)
    assert "bare: x z y # quick\n" in added
    assert justfile_text.with_dependency("bare", "y")(added) == added
    assert justfile_text.with_dependency("tier", "y")(justfile) == justfile
    assert justfile_text.with_dependency("bare", "y")(None) == ""
    named = justfile_text.with_variable("extra", lambda now: f'"{len(now)}"')(justfile)
    assert named.startswith(
        f'base := "a b"\nmore := base + " c" + loop\nloop := more\nextra := "{len(justfile)}"\n'
    )
    assert justfile_text.with_variable("base", lambda _: '""')(justfile) == justfile
    assert justfile_text.with_listed("base", "d")(justfile).startswith('base := "a b d"\n')
    assert justfile_text.with_listed("base", "a")(justfile) == justfile
    assert justfile_text.with_listed("more", "d")(justfile) == justfile
    assert justfile_text.with_listed("absent", "d")(justfile) == justfile
    assert justfile_text.with_listed("empty", "d")('empty := ""\n') == 'empty := "d"\n'
    assert justfile_text.with_listed("single", "d")("single := 'a'\n") == "single := 'a'\n"
    assert justfile_text.with_variable("first", lambda _: '""')("x:\n    echo\n") == (
        'first := ""\nx:\n    echo\n'
    )
    assert justfile_text.with_variable("first", lambda _: '""')(None).strip() == 'first := ""'


def test_an_upgraded_older_adoption_runs_every_gate_of_the_plugin_s_own_it_binds(
    tmp_path: Path,
) -> None:
    root = adopted.copy(adopted.adopted("0.8.2"), tmp_path / "repo")
    upgrade.apply(root, upgrade.plan(root, plugin_pin.PLUGIN).changes)
    binding = text(root, BINDING)
    justfile = text(root, JUSTFILE)
    ci = text(root, CI)
    tiers = conformance.tier_recipes(binding, justfile)
    for question in (
        "feature flags declared",
        "incidents tighten a gate",
        "safeguards bound before more instances",
        "architecture reviewed when its shape changes",
    ):
        row = next(r for r in project_bite.gate_rows(binding) if r.question == question)
        assert project_bite.SHIPPED.fullmatch(row.tool), row
        assert row.gate in justfile_text.reaches(justfile, tiers[f"tier{row.tier}"]), row
        if row.tier == "1":
            assert f" {row.gate}," in ci or f" {row.gate}]" in ci, row
    assert "| changed flags off and on | later: code:flag |" in binding
    assert FLAG_ROW in binding
    if shutil.which("just"):
        listed = subprocess.run(  # noqa: S603 # -- a fixed argv
            ["just", "--justfile", str(root / JUSTFILE), "--evaluate", "tier1_gates"],  # noqa: S607
            capture_output=True,
            text=True,
            check=True,
        ).stdout.split()
        assert {"incidents", "triggers", "conformance"} <= set(listed)


def test_a_row_the_upgrade_wrote_later_holds_once_its_kind_arrives(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = adopted.copy(merged_upgrade(), tmp_path / "repo")
    assert "| changed flags off and on | later: code:flag |" in text(root, BINDING)
    branch(root, "first")
    (root / "flags.toml").write_text(text(root, "flags.toml") + FLAG.format("one"))
    commit(root, "feat: the first flag")
    capsys.readouterr()
    assert triggers.main(["triggers.py", "--root", str(root), "--base", "main"]) == 0
    assert "'flag' has arrived" in capsys.readouterr().out
    git(root, "checkout", "-q", "main")
    git(root, "merge", "-q", "--ff-only", "first")
    branch(root, "second")
    (root / "flags.toml").write_text(text(root, "flags.toml") + "\n" + FLAG.format("two"))
    commit(root, "feat: the second flag")
    assert triggers.main(["triggers.py", "--root", str(root), "--base", "main"]) == 1
    assert "changed flags off and on" in capsys.readouterr().out


def test_the_owed_line_names_the_checks_that_do_not_run_until_it_is_paid(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = adopted.copy(merged_upgrade(), tmp_path / "repo")
    capsys.readouterr()
    assert owed.main(["owed.py", "--root", str(root)]) == 0
    line = capsys.readouterr().out
    assert "None of them stops a merge, and between upgrades the list only gets shorter." in line
    assert "Nothing fixes them by itself: ask an agent to." in line
    waiting = line.split("Checks that do not run until then: ")[1]
    assert "the weekly checks" in waiting
    assert "configuration hardening" in waiting
    assert json.dumps(line).count("\\n") == 1, "one line"


def test_an_always_asked_row_whose_tool_the_plugin_does_not_ship_is_an_agent_s() -> None:
    failure = "the Gates table has no 'strict types' row; a row is bound or none, never dropped"
    found = conformance.dropped_row(
        failure, "strict types", trigger="always", fired=conformance.Fired({}, frozenset())
    )
    assert isinstance(found.fix, conformance.Agent)
    assert found.stops == "strict types"


def test_a_workflow_without_the_plugin_variable_gains_the_flags_and_no_variable() -> None:
    template = conformance.template_file(CI)
    old = template.replace(f" --tier tier1{OVER} --report", " --report").replace(
        f"{OVER} --report", " --report"
    )
    without = old.replace(OVER_LINES, "").replace("  RATCHET_PLUGIN: ", "  PLUGIN: ")
    after = conformance.budget_flags("ci.yml")(without)
    assert f"tier0{OVER} --report" in after
    assert "  OVER:" not in after


def test_a_marker_above_every_job_belongs_to_no_job() -> None:
    assert conformance.job_of(["jobs:", "  # bind: toolchain setup"], 2) == "?"
    assert conformance.job_of(["name: x", "  # bind: toolchain setup"], 2) == "?"


def test_the_owner_is_told_an_agent_adds_a_door_on_a_branch_and_he_decides_at_the_merge() -> None:
    assert "agents may not" not in conformance.NO_DOOR
    assert "on a branch, and you decide at that merge" in conformance.NO_DOOR


def test_the_owner_hears_that_one_change_carries_the_fixes_and_he_merges_once() -> None:
    assert "guard path" not in upgrade.owing_words(3, approved=0)
    said = upgrade.owing_words(3, approved=2)
    assert " 2 are in guard paths: an agent can make all the fixes in one change" in said
    assert "you decide at that one merge" in said
    assert "The project owes 1 thing since" in upgrade.owing_words(1, approved=1)


def test_an_exported_tree_keeps_a_link_as_a_link(tmp_path: Path) -> None:
    root = repository(tmp_path / "repo", {"real.txt": "real\n"})
    (root / "link.txt").symlink_to("real.txt")
    commit(root, "chore: a link")
    target = tmp_path / "out"
    gatelib.export(root, "HEAD", target)
    assert (target / "link.txt").is_symlink()
    assert (target / "link.txt").readlink() == Path("real.txt")


def test_a_missing_architecture_section_is_written_with_its_table_padded(repo: Path) -> None:
    replace(BINDING, "## Architecture\n", "## Hunches\n")(repo)
    settle(repo)
    written = markdown_text.table(text(repo, BINDING), "## Architecture")
    assert written is not None
    assert written.lines == (
        "| Part   | Path                  | May depend on         |",
        "| ------ | --------------------- | --------------------- |",
        "| <part> | <`glob` of its files> | <parts, or `nothing`> |",
    )


CACHE_STEP = (
    "      - uses: actions/cache@abc # v6\n"
    "        with:\n"
    "          path: .cache\n"
    "          key: {key}{note}\n"
    "          restore-keys: |\n"
    "            tier0-\n"
    "      - run: just tier0\n"
)


def cached(root: Path, key: str, note: str = "") -> None:
    (root / CI).write_text(CACHE_STEP.format(key=key, note=note), encoding="utf-8")


def cache_findings(root: Path) -> list[conformance.Finding]:
    return [found for found in conformance.check_speed(root) if "cache key" in found.problem]


def test_a_cache_key_with_no_per_run_part_is_red_and_the_edit_clears_it_keeping_its_comment(
    repo: Path,
) -> None:
    cached(repo, "tier0-${{ hashFiles('**/*.lock') }}", " # bind: lockfiles")
    (found,) = cache_findings(repo)
    assert found.path == CI
    assert isinstance(found.fix, conformance.Edit)
    assert isinstance(found.fix.otherwise, conformance.Agent)
    after = found.fix.want(text(repo, CI))
    assert "key: tier0-${{ hashFiles('**/*.lock') }}-${{ github.sha }} # bind: lockfiles\n" in after
    assert "restore-keys: |\n            tier0-\n" in after
    (repo / CI).write_text(after, encoding="utf-8")
    assert cache_findings(repo) == []


@pytest.mark.parametrize(
    ("key", "ended"),
    [
        ("tier0-${{ runner.os }}", "tier0-${{ runner.os }}-${{ github.sha }}"),
        ('"tier0-${{ runner.os }}"', '"tier0-${{ runner.os }}-${{ github.sha }}"'),
        ("'tier0'", "'tier0-${{ github.sha }}'"),
    ],
)
def test_the_edit_ends_a_plain_or_quoted_key_inside_its_quotes(
    repo: Path, key: str, ended: str
) -> None:
    cached(repo, key)
    (found,) = cache_findings(repo)
    assert isinstance(found.fix, conformance.Edit)
    after = found.fix.want(text(repo, CI))
    assert f"key: {ended}\n" in after
    (repo / CI).write_text(after, encoding="utf-8")
    assert cache_findings(repo) == []


@pytest.mark.parametrize("part", ["github.sha", "github.run_id"])
def test_a_cache_key_ending_in_the_run_is_green(repo: Path, part: str) -> None:
    cached(repo, "tier0-${{ runner.os }}-${{ " + part + " }}")
    assert cache_findings(repo) == []


def test_cache_restore_step_with_input_key_does_not_fail_while_cache_save_requires_per_run_key(
    repo: Path,
) -> None:
    split_cache = (
        "name: ci\non: push\nconcurrency:\n  group: ci\njobs:\n"
        "  build:\n    runs-on: ubuntu-latest\n    steps:\n"
        "      - uses: actions/cache/restore@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6\n"
        "        with:\n"
        "          path: .build-cache\n"
        "          key: build-${{ runner.os }}-1.82-${{ hashFiles('**/*.lock') }}\n"
        "          restore-keys: |\n"
        "            build-${{ runner.os }}-1.82-\n"
        "      - run: just build\n"
        "      - uses: actions/cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6\n"
        "        with:\n"
        "          path: .build-cache\n"
        "          key: b-${{ runner.os }}-1.82-${{ hashFiles('**/*.lock') }}-${{ github.sha }}\n"
    )
    (repo / CI).write_text(split_cache, encoding="utf-8")
    assert cache_findings(repo) == []

    bad_save = split_cache.replace("-${{ github.sha }}", "")
    (repo / CI).write_text(bad_save, encoding="utf-8")
    assert len(cache_findings(repo)) == 1


def test_a_merge_workflow_without_a_cache_is_not_flagged(repo: Path) -> None:
    (repo / ".github/workflows/merge.yml").write_text("name: merge\njobs: {}\n", encoding="utf-8")
    assert [found for found in cache_findings(repo) if found.path.endswith("merge.yml")] == []


def test_a_merge_workflow_that_reads_tier_2_its_own_way_is_left_for_an_agent_to_pass_tier_1(
    repo: Path,
) -> None:
    merge = ".github/workflows/merge.yml"
    lines = text(repo, merge).splitlines(keepends=True)
    own = "".join(line for line in lines if not line.lstrip().startswith("tier1="))
    own = own.replace('--tier1 "$tier1" --deep "$answer"', '--deep "$deep"')
    own = own.replace('answer="$RUNNER_TEMP/deep.json"\n', "")
    own = own.replace('need="$(', 'deep="$(')
    (repo / merge).write_text(own, encoding="utf-8")
    left = [f for f in settle(repo) if "--tier1" in f.problem]
    assert text(repo, merge) == own
    assert [f.path for f in left] == [merge]
    assert isinstance(left[0].fix, conformance.Agent)


def without_tier1(root: Path) -> str:
    merge = ".github/workflows/merge.yml"
    lines = text(root, merge).splitlines(keepends=True)
    kept = "".join(line for line in lines if not line.lstrip().startswith("tier1="))
    return kept.replace('--tier1 "$tier1" --deep "$answer"', '--deep "$answer"')


def test_tier_1_is_read_at_the_indent_of_the_merge_workflows_own_tier_2_line(repo: Path) -> None:
    merge = ".github/workflows/merge.yml"
    deeper = "".join(
        f"    {line}" if line.lstrip().startswith("answer=") else line
        for line in without_tier1(repo).splitlines(keepends=True)
    )
    (repo / merge).write_text(deeper, encoding="utf-8")
    assert not [f for f in settle(repo) if "--tier1" in f.problem]
    lines = text(repo, merge).splitlines()
    read, answer = (
        next(line for line in lines if line.lstrip().startswith(k)) for k in ("tier1=", "answer=")
    )
    assert len(read) - len(read.lstrip()) == len(answer) - len(answer.lstrip())


def test_tier_1_is_passed_on_the_judges_call_and_not_on_a_line_above_that_names_tier_2(
    repo: Path,
) -> None:
    merge = ".github/workflows/merge.yml"
    lines = without_tier1(repo).splitlines(keepends=True)
    at = next(i for i, line in enumerate(lines) if line.lstrip().startswith("answer="))
    indent = lines[at][: len(lines[at]) - len(lines[at].lstrip())]
    lines.insert(at + 1, f"{indent}echo 'judging with --deep \"$answer\"'\n")
    (repo / merge).write_text("".join(lines), encoding="utf-8")
    settle(repo)
    written = text(repo, merge).splitlines()
    [call] = [line for line in written if "--target" in line]
    assert '--tier1 "$tier1" --deep "$answer"' in call
    assert not [line for line in written if line.lstrip().startswith("echo") and "--tier1" in line]


def test_upgrading_a_0_13_3_project_rewrites_all_three_with_no_deep_ceiling(
    tmp_path: Path,
) -> None:
    root = adopted.copy(adopted.adopted("0.13.3"), tmp_path / "repo")
    commit(root, "chore: adopted at 0.13.3")
    branch(root, "upgrade")
    assert upgrade.main(["upgrade.py", "--root", str(root), "--apply"]) == 0
    pin = plugin_pin.pinned(text(root, BINDING))
    assert pin is not None
    assert pin.commit in text(root, DEEP)
    assert "runs-on: ubuntu-slim" in text(root, DEEP)
    assert "--shard-check" in text(root, DEEP)
    assert "cancel-in-progress: false" in text(root, DEEP)
    assert "\n  speaks:\n" in text(root, DEEP)
    merge_path = ".github/workflows/merge.yml"
    assert pin.commit in text(root, merge_path)
    assert "--deep" in text(root, merge_path)
    assert "[ceilings.deep]" not in text(root, THRESHOLDS)
    assert conformance.run(root) == 0


def test_upgrading_a_0_13_3_project_with_a_hand_edited_merge_workflow_owes_it(
    tmp_path: Path,
) -> None:
    root = adopted.copy(adopted.adopted("0.13.3"), tmp_path / "repo")
    merge_path = ".github/workflows/merge.yml"
    own = text(root, merge_path).replace('tier2="$(', 'deep="$(').replace('"$tier2"', '"$deep"')
    (root / merge_path).write_text(own, encoding="utf-8")
    commit(root, "chore: adopted at 0.13.3 with hand-edited merge")
    branch(root, "upgrade")
    assert upgrade.main(["upgrade.py", "--root", str(root), "--apply"]) == 0
    pin = plugin_pin.pinned(text(root, BINDING))
    assert pin is not None
    assert pin.commit in text(root, DEEP)
    assert "runs-on: ubuntu-slim" in text(root, DEEP)
    assert "--shard-check" in text(root, DEEP)
    assert "--deep" not in text(root, merge_path)
    owed_merge = [e for e in owed.read(root).entries if e.path == merge_path]
    assert owed_merge
    assert conformance.run(root) == 0


def test_a_run_id_the_justfile_sets_without_exporting_it_is_exported(repo: Path) -> None:
    replace(JUSTFILE, "export RATCHET_RUN :=", "RATCHET_RUN :=")(repo)
    [found] = [f for f in conformance.findings(repo) if "RATCHET_RUN" in f.problem]
    assert isinstance(found.fix, conformance.Auto)
    once = found.fix.want(text(repo, JUSTFILE))
    assert found.fix.want(once) == once
    exported = next(line for line in once.splitlines() if "RATCHET_RUN :=" in line)
    assert exported.startswith("export ")
    settle(repo)
    assert not [f for f in conformance.findings(repo) if "RATCHET_RUN" in f.problem]


def test_a_justfile_with_no_run_id_and_no_plugin_line_is_left_for_an_agent_to_export_it(
    repo: Path,
) -> None:
    justfile = text(repo, JUSTFILE)
    run = next(line for line in justfile.splitlines() if line.startswith("export RATCHET_RUN"))
    replace(JUSTFILE, run + "\n", "")(repo)
    [found] = [f for f in conformance.findings(repo) if "RATCHET_RUN" in f.problem]
    renamed = text(repo, JUSTFILE).replace("ratchet_cli :=", "ratchet_cli  :=")
    assert found.fix.want(renamed) == renamed


def test_a_justfile_check_and_check_fast_in_the_previous_form_gain_budget_loop(
    repo: Path,
) -> None:
    before = text(repo, JUSTFILE)
    replace(JUSTFILE, " --budget loop", "")(repo)
    found = conformance.findings(repo)
    assert [(f.path, type(f.fix)) for f in found] == [
        (JUSTFILE, conformance.Auto),
        (JUSTFILE, conformance.Auto),
    ]
    assert settle(repo) == []
    assert text(repo, JUSTFILE) == before
    assert conformance.with_loop_budget("check")(None) == ""
    assert conformance.with_loop_budget("check")("other:\n    true\n") == "other:\n    true\n"
    assert conformance.with_loop_budget("nonexistent")("check:\n    true\n") == "check:\n    true\n"


def test_a_justfile_check_and_check_fast_with_extra_prerequisites_gain_budget_loop(
    repo: Path,
) -> None:
    before = text(repo, JUSTFILE)
    with_prereq = (
        before.replace(" --budget loop", "")
        .replace("check: plugin-pin\n", "check: plugin-pin install\n", 1)
        .replace("check-fast: plugin-pin\n", "check-fast: plugin-pin install\n", 1)
    )
    (repo / JUSTFILE).write_text(with_prereq, encoding="utf-8")
    found = conformance.findings(repo)
    assert [(f.path, type(f.fix)) for f in found] == [
        (JUSTFILE, conformance.Auto),
        (JUSTFILE, conformance.Auto),
    ]
    assert settle(repo) == []
    upgraded = text(repo, JUSTFILE)
    assert "check: plugin-pin install\n" in upgraded
    assert "check-fast: plugin-pin install\n" in upgraded
    assert upgraded == before.replace(
        "check: plugin-pin\n", "check: plugin-pin install\n", 1
    ).replace("check-fast: plugin-pin\n", "check-fast: plugin-pin install\n", 1)

    edited_body = with_prereq.replace(
        "{{parallel}} --first {{tier0_gates}} {{serial0}}",
        "{{parallel}} --jobs 2 --first {{tier0_gates}} {{serial0}}",
    )
    (repo / JUSTFILE).write_text(edited_body, encoding="utf-8")
    left = settle(repo)
    assert len(left) == 1
    assert isinstance(left[0].fix, conformance.Agent)
    assert text(repo, JUSTFILE) == edited_body.replace(
        "{{parallel}} --fail-fast", "{{parallel}} --budget loop --fail-fast"
    )


def test_a_hand_edited_justfile_check_without_budget_loop_is_left_for_an_agent(
    repo: Path,
) -> None:
    replace(
        JUSTFILE,
        "{{parallel}} --budget loop --first {{tier0_gates}} {{serial0}}",
        "{{parallel}} --jobs 2 --first {{tier0_gates}} {{serial0}}",
    )(repo)
    written = text(repo, JUSTFILE)
    [found] = settle(repo)
    assert found.path == JUSTFILE
    assert "--budget loop" in found.problem
    assert isinstance(found.fix, conformance.Agent)
    assert text(repo, JUSTFILE) == written


def test_a_justfile_check_recipes_gain_first_tier0_and_upgrade_across_both_flags(
    repo: Path,
) -> None:
    before = text(repo, JUSTFILE)
    replace(JUSTFILE, " --first {{tier0_gates}}", "")(repo)
    found = conformance.findings(repo)
    assert [(f.path, type(f.fix)) for f in found] == [
        (JUSTFILE, conformance.Auto),
        (JUSTFILE, conformance.Auto),
        (JUSTFILE, conformance.Auto),
        (JUSTFILE, conformance.Auto),
    ]
    assert settle(repo) == []
    assert text(repo, JUSTFILE) == before
    replace(JUSTFILE, " --budget loop --first {{tier0_gates}}", "")(repo)
    replace(JUSTFILE, " --budget loop --fail-fast --first {{tier0_gates}}", " --fail-fast")(repo)
    replace(JUSTFILE, " --first {{tier0_gates}}", "")(repo)
    assert settle(repo) == []
    assert text(repo, JUSTFILE) == before
    assert conformance.with_first_tier0("check-deep")(None) == ""
    assert conformance.with_first_tier0("check-deep")("other:\n    true\n") == "other:\n    true\n"
    assert conformance.with_first_tier0("nonexistent")("check:\n    true\n") == "check:\n    true\n"
    replace(
        JUSTFILE,
        "{{parallel}} --budget loop --first {{tier0_gates}} {{serial0}}",
        "{{parallel}} --budget loop --jobs 2 {{serial0}}",
    )(repo)
    written = text(repo, JUSTFILE)
    [left] = settle(repo)
    assert left.path == JUSTFILE
    assert "--first {{tier0_gates}}" in left.problem
    assert isinstance(left.fix, conformance.Agent)
    assert text(repo, JUSTFILE) == written


def test_a_missing_loop_budget_ceiling_is_not_a_conformance_finding(repo: Path) -> None:
    assert "[ceilings.loop]" not in text(repo, THRESHOLDS)
    assert conformance.findings(repo) == []


def test_ci_gains_ratchet_run_and_loop_job_via_auto_edits_and_falls_back_when_hand_edited(
    repo: Path,
) -> None:
    before = text(repo, CI)
    without_run = before.replace(f"  {conformance.CI_RUN_MARKER}\n", "")
    without_both = without_run.split("\n  loop:\n", 1)[0] + "\n"
    (repo / CI).write_text(without_both, encoding="utf-8")
    found = conformance.findings(repo)
    assert {f.path for f in found} == {CI}
    assert all(isinstance(f.fix, conformance.Auto) for f in found), found
    assert settle(repo) == []
    assert text(repo, CI) == before

    no_env_src = without_both.replace(
        "env:\n  RATCHET_PLUGIN: ${{ github.workspace }}/ratchet\n",
        "",
    )
    no_env = conformance.with_ci_run("ci.yml")(no_env_src)
    assert f"env:\n  {conformance.CI_RUN_MARKER}\njobs:\n" in no_env
    assert conformance.with_ci_run("ci.yml")("name: bare\n") == "name: bare\n"

    custom = without_both.replace("\n  tier1-long:\n", "\n  custom:\n")
    (repo / CI).write_text(custom, encoding="utf-8")
    left = settle(repo)
    assert [f.path for f in left] == [CI]
    assert isinstance(left[0].fix, conformance.Agent)
    assert conformance.CI_LOOP_MARKER in left[0].problem
    assert conformance.CI_RUN_MARKER in text(repo, CI)
    assert conformance.with_ci_loop("ci.yml")("name: ci\n") == "name: ci\n"
    assert conformance.with_ci_loop("ci.yml")(
        "jobs:\n  proven:\n  tier0:\n  shape:\n  tier1:\n  tier1-long:\nfooter: 1\n"
    ).endswith("footer: 1\n")
    assert conformance.with_ci_loop("ci.yml")(
        "jobs:\n  proven:\n  tier0:\n  shape:\n  tier1:\n  tier1-long:\n"
    ).endswith("  tier1-long:\n")


def test_ci_without_proven_gains_loop_job_via_auto_edit(repo: Path) -> None:
    before = text(repo, CI)
    without_proven = (
        before.split("\n  proven:\n", 1)[0]
        + "\n  tier0:\n"
        + before.split("\n  tier0:\n", 1)[1]
        .split("\n  loop:\n", 1)[0]
        .replace(
            "    if: ${{ !cancelled() && (needs.proven.result == 'skipped'"
            " || needs.proven.outputs.skip != 'true') }}\n"
            "    needs: proven\n",
            "",
        )
        + "\n"
    )
    (repo / CI).write_text(without_proven, encoding="utf-8")
    found = conformance.findings(repo)
    assert [(f.path, type(f.fix)) for f in found] == [(CI, conformance.Auto)]
    assert settle(repo) == []
    upgraded = text(repo, CI)
    loop_block = upgraded.split("\n  loop:\n", 1)[1]
    assert "    if: always() && !cancelled()\n" in loop_block
    assert "needs.proven" not in loop_block
    assert "    needs: [tier0, shape, tier1, tier1-long]\n" in loop_block


def test_deep_gains_shard_check_and_unsharded_bite_recipes_upgrade_via_auto_edits(
    repo: Path,
) -> None:
    before_deep = text(repo, DEEP)
    old_deep = (
        before_deep.replace(
            "justfile\\ndocs/process/binding.md\\nquality/",
            "justfile\\ndocs/process/binding.md",
        )
        .replace(
            "      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n"
            '        with: { repository: Simon-GitHub-Code/ratchet, ref: "'
            + "0" * 40
            + '", path: ratchet }\n',
            "",
            1,
        )
        .replace(
            "      - uses: actions/cache/restore@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6\n"
            "        with:\n"
            "          path: .ratchet/bite-timing.jsonl\n"
            "          key: bite-timing-${{ runner.os }}-${{ github.sha }}\n"
            "          restore-keys: |\n"
            "            bite-timing-${{ runner.os }}-\n"
            "      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7\n"
            "        with: { name: bite-timing, path: .ratchet/bite-timing.jsonl,"
            " if-no-files-found: ignore }\n"
            '      - run: \'"$RATCHET_BIN" bite --shard-check "${{ steps.shards.outputs.count }}"'
            " --timing .ratchet/bite-timing.jsonl'\n",
            "",
        )
    )
    assert old_deep != before_deep
    (repo / DEEP).write_text(old_deep, encoding="utf-8")
    found = conformance.findings(repo)
    assert [f.path for f in found] == [DEEP]
    assert isinstance(found[0].fix, conformance.Auto)
    assert settle(repo) == []
    assert text(repo, DEEP) == before_deep

    custom_deep = old_deep.replace("timeout-minutes: 2", "timeout-minutes: 5")
    (repo / DEEP).write_text(custom_deep, encoding="utf-8")
    left = settle(repo)
    assert [f.path for f in left] == [DEEP]
    assert isinstance(left[0].fix, conformance.Agent)
    assert conformance.DEEP_SHARD_CHECK_MARKER in left[0].problem
    assert conformance.with_deep_shard_check("deep.yml")("name: bare\n") == "name: bare\n"
    (repo / DEEP).write_text(before_deep, encoding="utf-8")

    before_just = text(repo, JUSTFILE)
    old_bite = next(s for s in conformance.OLD_BITE_RECIPES["bite"] if "ratchet_cli" in s)
    old_bite_all = next(s for s in conformance.OLD_BITE_RECIPES["bite-all"] if "ratchet_cli" in s)
    new_bite = "\n".join(justfile_text.definition(before_just, "bite"))
    new_bite_all = "\n".join(justfile_text.definition(before_just, "bite-all"))
    (repo / JUSTFILE).write_text(
        before_just.replace(new_bite, old_bite).replace(new_bite_all, old_bite_all),
        encoding="utf-8",
    )
    found_just = conformance.findings(repo)
    assert {f.path for f in found_just} == {JUSTFILE}
    assert all(isinstance(f.fix, conformance.Auto) for f in found_just)
    assert settle(repo) == []
    assert text(repo, JUSTFILE) == before_just


def test_plugin_choice_and_bite_all_timing_upgrade_via_auto_edits(repo: Path) -> None:
    before = text(repo, JUSTFILE)
    aged = before.replace("RATCHET_VERSIONS_DIR", "LEGACY_VERSIONS_DIR").replace(
        f" {conformance.BITE_TIMING_FLAG}", ""
    )
    assert aged != before
    (repo / JUSTFILE).write_text(aged, encoding="utf-8")
    found = conformance.findings(repo)
    assert {f.identity for f in found} == {
        "ratchet_plugin falls back to the marketplace",
        "bite-all-timing-weights",
    }
    assert all(isinstance(f.fix, (conformance.Auto, conformance.Edit)) for f in found)
    assert settle(repo) == []
    assert text(repo, JUSTFILE) == before
    legacy = before.replace(conformance.BITE_TIMING_FLAG, conformance.LEGACY_BITE_TIMING_FLAG)
    assert legacy != before
    assert conformance.with_bite_timing(legacy) == before
    assert conformance.with_bite_timing("other:\n    true\n") == "other:\n    true\n"
    assert list(conformance.check_bite_timing("other:\n    true\n")) == []


def test_deep_bite_timing_upgrades_custom_shape_jobs_automatically(repo: Path) -> None:
    before = text(repo, DEEP).replace("timeout-minutes: 2", "timeout-minutes: 5")
    download_action = "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8"
    stripped = (
        before.replace(
            "      - uses: actions/cache/restore@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6\n"
            "        with:\n"
            "          path: .ratchet/bite-timing.jsonl\n"
            "          key: bite-timing-${{ runner.os }}-${{ github.sha }}\n"
            "          restore-keys: |\n"
            "            bite-timing-${{ runner.os }}-\n"
            "      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7\n"
            "        with: { name: bite-timing, path: .ratchet/bite-timing.jsonl,"
            " if-no-files-found: ignore }\n",
            "",
            1,
        )
        .replace(f" {conformance.BITE_TIMING_FLAG}", "")
        .replace(
            f"      - uses: {download_action}\n"
            "        if: matrix.gate == 'bite-all'\n"
            "        continue-on-error: true\n"
            "        with: { name: bite-timing, path: .ratchet }\n",
            "",
            1,
        )
        .replace(
            f"      - uses: {download_action}\n"
            "        continue-on-error: true\n"
            '        with: { pattern: "timing-bite-all-*", path: .ratchet/bite-timings }\n'
            "      - id: merge-timing\n"
            "        run: |\n"
            '          "$RATCHET_BIN" bite'
            " --merge-timing .ratchet/bite-timings --out .ratchet/bite-timing.jsonl\n"
            '          if [ -s .ratchet/bite-timing.jsonl ]; then echo "has_timing=true"'
            ' >> "$GITHUB_OUTPUT"; fi\n'
            "      - uses: actions/cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6\n"
            "        if: steps.merge-timing.outputs.has_timing == 'true'\n"
            "        with:\n"
            "          path: .ratchet/bite-timing.jsonl\n"
            "          key: bite-timing-${{ runner.os }}-${{ github.sha }}-${{ github.run_id }}\n",
            "",
            1,
        )
    )
    assert stripped != before
    (repo / DEEP).write_text(stripped, encoding="utf-8")
    found = conformance.findings(repo)
    assert [f.path for f in found] == [DEEP]
    assert isinstance(found[0].fix, conformance.Auto)
    assert settle(repo) == []
    assert text(repo, DEEP) == before

    want = conformance.with_deep_bite_timing("deep.yml")
    assert want(before) == before
    assert want("name: bare\n") == "name: bare\n"
    already_flagged = stripped.replace(
        '--shard-check "${{ steps.shards.outputs.count }}"',
        f'--shard-check "${{{{ steps.shards.outputs.count }}}}" {conformance.BITE_TIMING_FLAG}',
        1,
    )
    assert want(already_flagged) == before
    legacy_line = stripped.replace(
        '\'"$RATCHET_BIN" bite --shard-check "${{ steps.shards.outputs.count }}"\'',
        'python3 "$RATCHET_PLUGIN/scripts/project_bite.py"'
        ' --shard-check "${{ steps.shards.outputs.count }}"',
        1,
    )
    assert conformance.BITE_TIMING_FLAG in want(legacy_line)
