import shutil
from pathlib import Path

import pytest

import architecture
import conformance
import owed
import project_bite
import triggers
from tests.repos import repository
from tests.test_conformance import BINDING, Mutate, pristine, remove, replace

RECORD = conformance.SELF_TEST_RECORD


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    shutil.copytree(pristine(), tmp_path / "repo", symlinks=True)
    return tmp_path / "repo"


def lines(root: Path) -> list[str]:
    return [str(finding) for finding in conformance.check_architecture(root)]


def test_a_declared_architecture_with_a_whole_record_is_green(repo: Path) -> None:
    assert lines(repo) == []


@pytest.mark.parametrize(
    ("mutate", "failure"),
    [
        (
            replace(BINDING, f"- Decision: `{RECORD}`", "- Decision: <the record>"),
            f"{BINDING}: the Architecture section's '- Decision:' line names no record",
        ),
        (
            replace(BINDING, f"- Decision: `{RECORD}`", "- Decision: docs/adr/0002.md"),
            f"{BINDING}: the Architecture section's '- Decision:' line names no record",
        ),
        (
            remove(RECORD),
            f"{BINDING}: the architecture decision record {RECORD} is not a record under",
        ),
        (
            replace(BINDING, f"`{RECORD}`", "`docs/adr/../../AGENTS.md`"),
            f"{BINDING}: the architecture decision record docs/adr/../../AGENTS.md is not",
        ),
        (
            replace(BINDING, f"`{RECORD}`", "`AGENTS.md`"),
            f"{BINDING}: the architecture decision record AGENTS.md is not a record",
        ),
        (
            replace(BINDING, conformance.SELF_TEST_PARTS, ""),
            f"{BINDING}: the Architecture section declares no part",
        ),
        (
            replace(BINDING, "| Part | Path | May depend on |", "| Layer | Path | May import |"),
            f"{BINDING}: the Architecture section declares no part",
        ),
        (
            replace(BINDING, "| rules | `src/rules/**` |", "| rules | <globs> |"),
            f"{BINDING}: the Architecture table's row 'rules' has a cell still to fill",
        ),
        (
            replace(BINDING, "| rules | `src/rules/**` |", "| rules | src/rules |"),
            f"{BINDING}: part 'rules' gives no path in backticks",
        ),
        (
            replace(BINDING, "`src/cli/**` | rules |", "`src/cli/**` | rules, ghost |"),
            f"{BINDING}: part 'command' may depend on 'ghost', which the Architecture table",
        ),
        (
            replace(RECORD, "## Decision\n", "## Choice\n"),
            f"{RECORD}: has no '## Decision' section",
        ),
        (
            replace(RECORD, "- Chosen by: the owner", "- Chosen by: <who>"),
            f"{RECORD}: says under '## Decision' no '- Chosen by:' line",
        ),
        (
            replace(RECORD, "- **One file**", "**One file**"),
            f"{RECORD}: lists 1 alternative under '## Considered options'; at least 2",
        ),
        (
            replace(RECORD, "## Considered options", "## Options"),
            f"{RECORD}: lists 0 alternatives under '## Considered options'",
        ),
        (
            replace(RECORD, "## Reversal cost", "## Reversal"),
            f"{RECORD}: says nothing under '## Reversal cost'",
        ),
    ],
)
def test_each_gap_is_one_red_line(repo: Path, mutate: Mutate, failure: str) -> None:
    mutate(repo)
    found = lines(repo)
    assert any(line.startswith(failure) for line in found), found
    assert all(line in conformance.failures(repo) for line in found)


def test_a_binding_without_the_section_gets_the_templates_and_the_rest_is_an_agents(
    repo: Path,
) -> None:
    text = (repo / BINDING).read_text(encoding="utf-8")
    start = text.index(architecture.SECTION)
    end = text.index("\n## ", start + 1)
    (repo / BINDING).write_text(text[:start] + text[end + 1 :], encoding="utf-8")
    (finding,) = conformance.findings(repo)
    assert finding.problem.startswith("has no '## Architecture' section")
    assert isinstance(finding.fix, conformance.Auto)
    with conformance.made(repo, finding.path, finding.fix.want):
        after = lines(repo)
    assert after == [
        f"{BINDING}: {architecture.NO_RECORD}",
        f"{BINDING}: the Architecture table's row '<part>' has a cell still to fill",
        (
            f"{BINDING}: the Architecture section's '- Published interface:' line is still the"
            " template's placeholder"
        ),
    ]


def test_a_missing_binding_is_left_to_the_binding_check(repo: Path) -> None:
    remove(BINDING)(repo)
    assert lines(repo) == []


def test_the_record_readers_take_only_structure() -> None:
    whole = (
        "# A\n\n## Decision\n\nIt.\n\n- Chosen by: the recommendation\n\n"
        "## Considered options\n\n- **B**: no.\n- **C**: no.\n\n"
        "## Reversal cost\n\nA day to move the store, nothing else redone.\n"
    )
    assert architecture.record_problems(whole) == []


def test_topology_and_floor_proofs_are_enforced_and_never_owed(repo: Path) -> None:
    assert list(conformance.check_topology(repo)) == []
    assert list(conformance.check_floor_proofs(repo)) == []
    assert owed.never(("topology", "docs/process/binding.md", "any"))
    assert owed.never(("floor_proofs", "quality/bites.toml", "any"))

    binding = repo / BINDING
    binding.write_text(
        binding.read_text(encoding="utf-8").replace(
            "- Composition root: `src/cli/**`",
            "- Composition root: none: pure library with no concrete adapter wiring",
        ),
        encoding="utf-8",
    )
    bites = repo / project_bite.REGISTRY
    bites.write_text(
        bites.read_text(encoding="utf-8").replace('proof = "adapter-wired-outside-root"\n', ""),
        encoding="utf-8",
    )
    assert list(conformance.check_topology(repo)) == []

    bites.write_text(
        bites.read_text(encoding="utf-8")
        .replace('proof = "intra-part-cycle"\n', "")
        .replace('proof = "type-escape"\n', "")
        .replace('proof = "silent-catch"\n', ""),
        encoding="utf-8",
    )
    topo = [str(f) for f in conformance.check_topology(repo)]
    floor = [str(f) for f in conformance.check_floor_proofs(repo)]
    assert any("intra-part-cycle" in line for line in topo)
    assert any("type-escape" in line for line in floor)
    assert any("silent-catch" in line for line in floor)
    assert project_bite.proof_of(project_bite.Unplantable("lint", "a")) is None


def test_coverage_unrecorded_and_untrusted_input_trigger_guards(repo: Path, tmp_path: Path) -> None:
    justfile = repo / "justfile"
    thresholds = repo / "quality/thresholds.toml"
    assert list(conformance.coverage_unrecorded_problems(repo)) == []

    original_just = justfile.read_text(encoding="utf-8")
    justfile.write_text(original_just.replace(" --check-unrecorded", ""), encoding="utf-8")
    assert list(conformance.coverage_unrecorded_problems(repo)) == []

    thresholds.write_text(
        thresholds.read_text(encoding="utf-8")
        + '\n[python.coverage.core]\npaths = ["src/core/**"]\nabsolute = true\n',
        encoding="utf-8",
    )
    missing = [str(f) for f in conformance.coverage_unrecorded_problems(repo)]
    assert len(missing) == 1
    assert "--check-unrecorded" in missing[0]

    justfile.write_text(original_just, encoding="utf-8")
    assert list(conformance.coverage_unrecorded_problems(repo)) == []
    justfile.unlink()
    assert list(conformance.coverage_unrecorded_problems(repo)) == []

    git_repo = repository(tmp_path / "gitrepo", {"src/app.py": "x = 1\n"})
    binding = repo / BINDING
    text = binding.read_text(encoding="utf-8")
    kinds, _ = triggers.parse(text)
    assert list(conformance.untrusted_input_trigger_problems(git_repo, kinds)) == []

    active = {
        "entry-point": triggers.Kind("entry-point", ("src/**",), None),
        "untrusted-input": triggers.Kind("untrusted-input", ("src/parsers/**",), None),
    }
    found = [str(f) for f in conformance.untrusted_input_trigger_problems(git_repo, active)]
    assert len(found) == 1
    assert "empty folder glob" in found[0]

    inactive_entry = {
        "entry-point": triggers.Kind("entry-point", ("nonexistent/**",), None),
        "untrusted-input": triggers.Kind("untrusted-input", ("src/parsers/**",), None),
    }
    assert list(conformance.untrusted_input_trigger_problems(git_repo, inactive_entry)) == []

    matched_untrusted = {
        "entry-point": triggers.Kind("entry-point", ("src/**",), None),
        "untrusted-input": triggers.Kind("untrusted-input", ("src/**",), None),
    }
    assert list(conformance.untrusted_input_trigger_problems(git_repo, matched_untrusted)) == []
