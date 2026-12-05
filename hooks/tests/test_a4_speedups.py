from __future__ import annotations

import json
from typing import TYPE_CHECKING

import budget
import ci_jobs
import loop_budget
import pages_lane
import project_bite
import runrecord
from ratchet_guards import gh, verdict
from ratchet_guards.context import Context
from tests.repos import commit, git, repository, write
from tests.support import MANIFEST as GUARD_MANIFEST
from tests.support import ROOT, FakeFilesystem, make_guard

if TYPE_CHECKING:
    from pathlib import Path

    import pytest

MANIFEST = '[[group]]\nname = "process"\nreason = "Method rules"\npaths = ["docs/process/**"]\n'

BINDING = """# Quality gate binding

## Gates

- Application types: service
- Life events: none

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| mutation | mutmut | 2 | | `just mutation` |
| expired flags | ratchet | 2 | | `just flags-expired` |
| proof | ratchet | 2 | | `just bite-all` |

## Speed

- Shards: 4
"""

JUSTFILE_TIER2_JOBS = """
tier2_gates := "mutation flags-expired bite-all"
tier2_sharded := "mutation bite-all"
tier2_jobs := "mutation bite-all rest"
mutation:
    echo mut
flags-expired:
    echo flags
bite-all:
    echo bite
"""

JUSTFILE_TIER2_LEGACY = """
tier2_gates := "mutation flags-expired bite-all"
tier2_sharded := "mutation bite-all"
mutation:
    echo mut
flags-expired:
    echo flags
bite-all:
    echo bite
"""


def main_repo(tmp_path: Path, justfile: str) -> Path:
    root = repository(
        tmp_path / "repo",
        {
            "docs/process/binding.md": BINDING,
            "guards/manifest.toml": MANIFEST,
            "justfile": justfile,
            "docs/guide.md": "# Guide\n",
            "src/app.py": "x = 1\n",
        },
    )
    write(root, "docs/guide.md", "# Updated guide\n")
    commit(root, "docs: update guide")
    return root


def test_classify_deep_push_fail_closed_and_active(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("RATCHET_BITING", raising=False)
    monkeypatch.delenv("RATCHET_FULL", raising=False)
    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")
    root = main_repo(tmp_path, JUSTFILE_TIER2_JOBS)

    denied_prev = pages_lane.classify_deep_push(root, previous_deep="red")
    assert denied_prev.active is False
    assert denied_prev.reason == "previous deep red"

    monkeypatch.setenv("GITHUB_EVENT_NAME", "schedule")
    denied_sched = pages_lane.classify_deep_push(root, previous_deep="green")
    assert denied_sched.active is False
    assert denied_sched.reason == "event schedule"

    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")
    monkeypatch.setenv("RATCHET_FULL", "1")
    denied_full = pages_lane.classify_deep_push(root, previous_deep="green")
    assert denied_full.active is False
    assert denied_full.reason == "forced full"

    monkeypatch.delenv("RATCHET_FULL", raising=False)
    active = pages_lane.classify_deep_push(root, previous_deep="green")
    assert active.active is True
    assert active.files == ("docs/guide.md",)

    kept, skipped = pages_lane.filter_deep_gates(["flags-expired", "mutation", "bite-all"], active)
    assert kept == ["flags-expired"]
    assert skipped == ["mutation", "bite-all"]
    assert (
        pages_lane.deep_summary(active, ["mutation"])
        == "pages-lane: docs-only main push (1 file); skipped 1 tier-2 job"
    )
    assert (
        pages_lane.deep_summary(
            pages_lane.Decision(active=True, files=("a.md", "b.md")),
            ["mutation", "bite-all"],
        )
        == "pages-lane: docs-only main push (2 files); skipped 2 tier-2 jobs"
    )

    inactive = pages_lane.full("no")
    assert pages_lane.filter_deep_gates(["mutation"], inactive) == (["mutation"], [])


def test_ci_jobs_deep_skips_code_jobs_on_docs_push_with_green_previous(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.delenv("RATCHET_BITING", raising=False)
    monkeypatch.delenv("RATCHET_FULL", raising=False)
    monkeypatch.setenv("GITHUB_EVENT_NAME", "push")

    root_jobs = main_repo(tmp_path / "jobs", JUSTFILE_TIER2_JOBS)
    out_jobs = tmp_path / "jobs.out"
    assert (
        ci_jobs.main(
            [
                "ci_jobs.py",
                "--root",
                str(root_jobs),
                "--deep",
                "--previous-deep",
                "green",
                "--output",
                str(out_jobs),
            ]
        )
        == 0
    )
    lines_jobs = dict(line.split("=", 1) for line in out_jobs.read_text().splitlines())
    assert json.loads(lines_jobs["tier2"]) == ["rest"]
    assert json.loads(lines_jobs["tier2_long"]) == []
    assert "docs-only main push" in capsys.readouterr().out

    root_legacy = main_repo(tmp_path / "legacy", JUSTFILE_TIER2_LEGACY)
    out_legacy = tmp_path / "legacy.out"
    assert (
        ci_jobs.main(
            [
                "ci_jobs.py",
                "--root",
                str(root_legacy),
                "--deep",
                "--previous-deep",
                "green",
                "--output",
                str(out_legacy),
            ]
        )
        == 0
    )
    lines_legacy = dict(line.split("=", 1) for line in out_legacy.read_text().splitlines())
    assert json.loads(lines_legacy["tier2"]) == ["flags-expired"]
    assert json.loads(lines_legacy["tier2_long"]) == []

    root_skip_rest = main_repo(
        tmp_path / "skip_rest",
        """
tier2_gates := "mutation fuzz"
tier2_sharded := "mutation"
tier2_jobs := "mutation rest"
mutation:
    echo mut
fuzz:
    echo fuzz
""",
    )
    out_skip_rest = tmp_path / "skip_rest.out"
    assert (
        ci_jobs.main(
            [
                "ci_jobs.py",
                "--root",
                str(root_skip_rest),
                "--deep",
                "--previous-deep",
                "green",
                "--output",
                str(out_skip_rest),
            ]
        )
        == 0
    )
    lines_skip_rest = dict(line.split("=", 1) for line in out_skip_rest.read_text().splitlines())
    assert json.loads(lines_skip_rest["tier2"]) == []
    assert json.loads(lines_skip_rest["tier2_long"]) == []

    root_none_skipped = main_repo(
        tmp_path / "none_skipped",
        """
tier2_gates := "flags-expired"
tier2_sharded := ""
flags-expired:
    echo flags
""",
    )
    out_none = tmp_path / "none.out"
    capsys.readouterr()
    assert (
        ci_jobs.main(
            [
                "ci_jobs.py",
                "--root",
                str(root_none_skipped),
                "--deep",
                "--previous-deep",
                "green",
                "--output",
                str(out_none),
            ]
        )
        == 0
    )
    assert capsys.readouterr().out == ""

    out_full = tmp_path / "full.out"
    assert (
        ci_jobs.main(
            [
                "ci_jobs.py",
                "--root",
                str(root_legacy),
                "--deep",
                "--output",
                str(out_full),
            ]
        )
        == 0
    )
    lines_full = dict(line.split("=", 1) for line in out_full.read_text().splitlines())
    assert json.loads(lines_full["tier2_long"]) == ["mutation", "bite-all"]


def test_split_local_and_ci_ceilings_and_cold_margin(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    thresholds_text = """
[ceilings.loop]
seconds = 300
local_seconds = 600
ci_seconds = 180
cold_margin = 1.5

[ceilings.seconds]
test = 100

[ceilings.local_seconds]
test = 240

[ceilings.ci_seconds]
test = 90
"""
    monkeypatch.delenv("CI", raising=False)
    assert budget.ceiling_of(thresholds_text, "test") == 240.0
    assert budget.ceiling_of(thresholds_text, "test", ci=True) == 90.0
    monkeypatch.setenv("CI", "true")
    assert budget.ceiling_of(thresholds_text, "test") == 90.0
    assert budget.ceiling_of(thresholds_text, "test", ci=False) == 240.0

    repo = tmp_path / "repo"
    (repo / "quality").mkdir(parents=True)
    (repo / "quality/thresholds.toml").write_text(thresholds_text, encoding="utf-8")
    assert loop_budget.budget_of(repo, place=loop_budget.Place.LOCAL) == 600.0
    assert loop_budget.budget_of(repo, place=loop_budget.Place.PULL_REQUEST) == 180.0
    assert loop_budget.budget_of(repo, place=loop_budget.Place.DEFAULT_BRANCH) == 180.0
    assert loop_budget.cold_margin_of(repo) == 1.5

    timing = repo / ".ratchet/timing.jsonl"
    timing.parent.mkdir(parents=True)
    timing.write_text(
        json.dumps(
            {
                "kind": runrecord.COLD_BUILD,
                "gate": "build",
                "seconds": 95.0,
                "warm": 5.0,
                "cold": 100.0,
                "cause": "no cache",
                "run": "run-1",
                "tree": "tree-1",
            }
        )
        + "\n",
        encoding="utf-8",
    )
    assert loop_budget.has_cold_build([], run="", tree="tree-1") is False
    result_cold = loop_budget.evaluate_run(
        repo,
        reading=loop_budget.Reading(seconds=240.0, m=1.0, machine_read=True),
        report=timing,
        options=loop_budget.EvalOptions(
            place=loop_budget.Place.PULL_REQUEST, run="run-1", tree="tree-1"
        ),
    )
    assert result_cold.budget == 270.0
    assert isinstance(result_cold.judgement, loop_budget.Within)

    (repo / "quality/thresholds.toml").write_text(
        "[ceilings.loop]\nseconds = 180\ncold_margin = 1.0\n", encoding="utf-8"
    )
    assert loop_budget.cold_margin_of(repo) == 1.0
    result_no_margin = loop_budget.evaluate_run(
        repo,
        reading=loop_budget.Reading(seconds=240.0, m=1.0, machine_read=True),
        report=timing,
        options=loop_budget.EvalOptions(
            place=loop_budget.Place.PULL_REQUEST, run="run-1", tree="tree-1"
        ),
    )
    assert result_no_margin.budget == 180.0
    assert isinstance(result_no_margin.judgement, loop_budget.Over)

    (repo / "quality/thresholds.toml").write_text("[invalid\n", encoding="utf-8")
    assert loop_budget.cold_margin_of(repo) == 1.0


def test_timing_weights_and_bite_shard_packing(tmp_path: Path) -> None:
    timing = tmp_path / "timing.jsonl"
    records = [
        {
            "kind": runrecord.FAULT,
            "gate": "lint",
            "bite": "slow-bite",
            "seconds": 90.0,
            "narrowed": False,
        },
        {
            "kind": runrecord.FAULT,
            "gate": "lint",
            "bite": "zero-bite",
            "seconds": 0.0,
            "narrowed": True,
        },
        {"key": "types", "status": "green", "seconds": 45.0},
        {"key": "types", "status": "green", "seconds": 60.0},
        {"key": "fast", "status": "green", "seconds": 2.0},
        {"key": "bad", "status": "failed", "seconds": 120.0},
        {"key": "weird", "status": "green", "seconds": True},
    ]
    timing.write_text("\n".join(json.dumps(r) for r in records) + "\n", encoding="utf-8")

    fault_hints, gate_hints = project_bite.timing_weights(timing)
    assert fault_hints == {("lint", "slow-bite"): 6}
    assert gate_hints == {"types": 4}

    row_lint = project_bite.Row("lint", "ruff", "0", "just lint")
    row_types = project_bite.Row("types", "ty", "0", "just types")
    fault = project_bite.Write("a.py", "def(")
    b_slow = project_bite.Bite("lint", "slow-bite", "why", fault)
    b_explicit = project_bite.Bite("lint", "explicit", "why", fault, weight=9)
    b_types = project_bite.Bite("types", "type-err", "why", fault)
    b_fast = project_bite.Bite("lint", "fast-bite", "why", fault)

    assert project_bite.fault_weight((row_lint, [b_slow]), gate_hints, fault_hints) == 6
    assert project_bite.fault_weight((row_lint, [b_explicit]), gate_hints, fault_hints) == 9
    assert project_bite.fault_weight((row_types, [b_types]), gate_hints, fault_hints) == 4
    assert project_bite.fault_weight((row_lint, [b_fast]), gate_hints, fault_hints) == 2

    tasks = [
        (row_lint, [b_slow]),
        (row_types, [b_types]),
        (row_lint, [b_fast]),
        (row_lint, [b_explicit]),
    ]
    assert project_bite.check_shards(tasks, 2, gate_hints=gate_hints, fault_hints=fault_hints) == 0
    s1 = project_bite.slice_tasks(
        tasks, project_bite.Shard(1, 2), gate_hints=gate_hints, fault_hints=fault_hints
    )
    s2 = project_bite.slice_tasks(
        tasks, project_bite.Shard(2, 2), gate_hints=gate_hints, fault_hints=fault_hints
    )
    assert len(s1) + len(s2) == len(tasks)
    assert project_bite.task_id(s1[0]) != project_bite.task_id(s2[0])

    repo = repository(
        tmp_path / "bite_repo",
        {
            "docs/process/binding.md": """# Binding

## Gates

- Application types: library
- Life events: none

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| lint | ruff | 0 | | `just lint` |
""",
            "quality/bites.toml": """
[[bite]]
gate = "lint"
name = "slow-bite"
write = { path = "a.py", content = "def(\\n" }
expect = "error"
""",
            "a.py": "x = 1\n",
        },
    )
    rel_timing = repo / ".ratchet/timing.jsonl"
    rel_timing.parent.mkdir(parents=True)
    rel_timing.write_text(timing.read_text(encoding="utf-8"), encoding="utf-8")
    git(repo, "add", ".")
    assert (
        project_bite.main(
            [
                "project_bite.py",
                "--root",
                str(repo),
                "--timing",
                ".ratchet/timing.jsonl",
                "--shard-check",
                "2",
            ]
        )
        == 0
    )
    assert (
        project_bite.main(
            ["project_bite.py", "--root", str(repo), "--timing", str(timing), "--shard", "2/2"]
        )
        == 0
    )


def test_project_bite_check_plantable_and_default_ref_advice(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert "git fetch origin" in verdict.RULES["default-ref"].way_out

    repo = repository(
        tmp_path / "plantable",
        {
            "docs/process/binding.md": """# Binding

## Gates

- Application types: library
- Life events: none

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| lint | ruff | 0 | | `just lint` |
""",
            "quality/bites.toml": """
[[bite]]
gate = "lint"
name = "stale-anchor"
replace = { path = "a.py", old = "x = 1", new = "def(" }
expect = "error"
""",
            "a.py": "x = 1\n",
        },
    )
    capsys.readouterr()
    assert project_bite.main(["project_bite.py", "--root", str(repo), "--check-plantable"]) == 0
    assert "bite: plantable: green (1 faults)" in capsys.readouterr().out

    (repo / "a.py").write_text("y = 2\n", encoding="utf-8")
    assert project_bite.main(["project_bite.py", "--root", str(repo), "--check-plantable"]) == 1
    assert "cannot be planted" in capsys.readouterr().out


def test_project_bite_merge_timing_and_gh_pr_title_guard(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    missing = tmp_path / "missing-timings"
    out = tmp_path / "merged" / "bite-timing.jsonl"
    assert (
        project_bite.main(["project_bite.py", "--merge-timing", str(missing), "--out", str(out)])
        == 0
    )
    assert "no timing records" in capsys.readouterr().out
    assert not out.exists()

    shards = tmp_path / "timings"
    (shards / "timing-bite-all-1").mkdir(parents=True)
    (shards / "timing-bite-all-2").mkdir(parents=True)
    (shards / "not-a-file.jsonl").mkdir()
    (shards / "timing-bite-all-1" / "timing.jsonl").write_text(
        '{"k":1}\n\n{"k":2}\n', encoding="utf-8"
    )
    (shards / "timing-bite-all-2" / "timing.jsonl").write_text(
        '{"k":2}\n{"k":3}\n', encoding="utf-8"
    )
    assert (
        project_bite.main(["project_bite.py", "--merge-timing", str(shards), "--out", str(out)])
        == 0
    )
    assert "merged 3 timing records" in capsys.readouterr().out
    assert out.read_text(encoding="utf-8").splitlines() == ['{"k":1}', '{"k":2}', '{"k":3}']

    fs = FakeFilesystem(
        manifest=GUARD_MANIFEST,
        contents={str(ROOT / "docs/process/binding.md"): "| commits | `just commits` |\n"},
    )
    guard = make_guard(filesystem=fs)
    ctx = Context(cwd=ROOT)
    assert gh.check(["gh", "pr", "create", "--title", "feat(core): valid title"], ctx, guard) == []
    assert gh.check(["gh", "pr", "create", "--title", "$PR_TITLE"], ctx, guard) == []
    assert gh.check(["gh", "pr", "create", "--body", "no title flag"], ctx, guard) == []
    assert gh.check(["gh", "pr", "create", "--title"], ctx, guard) == []

    too_long = "feat(core): " + "x" * 65
    v_long = gh.check(["gh", "pr", "create", "--title", too_long], ctx, guard)
    assert [v.rule for v in v_long] == ["pr-title"]
    assert "77 chars" in v_long[0].detail

    v_fmt = gh.check(["gh", "pr", "edit", "12", "-t=Add feature"], ctx, guard)
    assert [v.rule for v in v_fmt] == ["pr-title"]
    assert "not `type(scope): summary`" in v_fmt[0].detail

    v_dot = gh.check(["gh", "pr", "create", "-t", "fix(ci): drop trailing dot."], ctx, guard)
    assert [v.rule for v in v_dot] == ["pr-title"]
    assert "full stop" in v_dot[0].detail

    assert "Shorten or reformat" in verdict.RULES["pr-title"].way_out
