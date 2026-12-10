from __future__ import annotations

import json
from typing import TYPE_CHECKING

import drift
import route
from tests.repos import commit, repository, write

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


BINDING_WITH_PARTS = """# Binding

## Architecture

- Decision: `docs/adr/0002-arch.md`
- Composition root: `src/runtime.py`
- Published interface: none: not a library

| Part | Path | May depend on |
| --- | --- | --- |
| kernel | `src/kernel/**` | nothing |
| domains | `src/domains/**` | kernel |

## Test paths

- Tests: `tests/**`
- Generated: `src/generated/**`

## Limits

Functions stay under complexity 10; keep files under a 200-line runaway limit.
"""


def test_part_and_excluded_globs_and_file_limit() -> None:
    assert drift.part_globs(BINDING_WITH_PARTS) == ("src/kernel/**", "src/domains/**")
    assert drift.excluded_globs(BINDING_WITH_PARTS) == ("tests/**", "src/generated/**")
    assert drift.file_length_limit(BINDING_WITH_PARTS) == 200
    assert drift.part_globs("# No arch\n") == ()
    assert drift.file_length_limit("## Limits\n\nNo file limit here.\n") is None
    assert drift.file_length_limit("## Limits\n\n50 lines per file.\n") is None
    assert drift.file_length_limit("## Limits\n\n9000 lines per file.\n") is None
    assert drift.file_length_limit("## Limits\n\nMax 400 lines per module.\n") == 400
    assert (
        drift.file_length_limit(
            "## Limits\n\n"
            "400 lines per module; sub-rules under 120 lines; 40 files and 1500 lines.\n"
        )
        == 400
    )
    assert (
        drift.file_length_limit(
            "## Limits\n\n- **File length:** at most 400 non-blank lines per product file.\n"
        )
        == 400
    )
    assert drift.file_length_limit("## Limits\n\n- File length: 400 lines of code.\n") == 400
    assert (
        drift.excluded_globs(
            "## Test paths\n\n- Tests: none: no tests\n- Generated: <placeholder>\n"
        )
        == ()
    )


def test_is_product_path_with_and_without_declared_parts() -> None:
    parts = ("src/kernel/**", "src/domains/**")
    excluded = ("tests/**", "src/generated/**")
    assert drift.is_product_path("src/kernel/a.py", parts=parts, excluded=excluded)
    assert not drift.is_product_path("src/generated/x.py", parts=parts, excluded=excluded)
    assert not drift.is_product_path("docs/readme.md", parts=parts, excluded=excluded)
    assert not drift.is_product_path("uv.lock", parts=parts, excluded=excluded)
    assert not drift.is_product_path("justfile", parts=parts, excluded=excluded)
    assert drift.is_product_path("src/app.py", parts=(), excluded=())
    assert not drift.is_product_path("justfile", parts=(), excluded=())
    assert not drift.is_product_path("docs/guide.txt", parts=(), excluded=())
    assert not drift.is_product_path("src/app_test.py", parts=(), excluded=())


def test_parse_and_analyze_commits_cochange_and_hotspots() -> None:
    raw = "RATCHET_DRIFT_COMMIT\nsrc/a.py\nsrc/b.py\n\nRATCHET_DRIFT_COMMIT\nsrc/a.py"
    assert drift.parse_git_commits(raw) == [["src/a.py", "src/b.py"], ["src/a.py"]]
    assert drift.parse_git_commits("") == []

    total, co, hot = drift.analyze_commits([["a.py", "b.py"]] * 4)
    assert (total, co, hot) == (4, [], [])

    bulk = [f"f{i}.py" for i in range(drift.MAX_COMMIT_FILES + 5)]
    commits = [bulk, [], *([["a.py", "b.py"]] * 6), *([["c.py"]] * 12)]
    total, co, hot = drift.analyze_commits(commits, window=10)
    assert total == 10
    assert co == [drift.CoChange("a.py", "b.py", 6, 10)]
    assert hot == [drift.Hotspot("a.py", 6, 10), drift.Hotspot("b.py", 6, 10)]


def test_analyze_crowding() -> None:
    assert drift.analyze_crowding({"a.py": 190}, 200) is None
    assert drift.analyze_crowding({f"f{i}.py": 190 for i in range(6)}, None) is None
    counts = {f"big{i}.py": 180 for i in range(5)} | {f"small{i}.py": 40 for i in range(10)}
    crowding = drift.analyze_crowding(counts, 200)
    assert crowding == drift.Crowding(5, 15, 200)
    assert drift.analyze_crowding({f"small{i}.py": 40 for i in range(10)}, 200) is None


def test_end_to_end_drift_proposals_decline_and_retrigger(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(tmp_path / "repo")
    write(root, "docs/process/binding.md", BINDING_WITH_PARTS)
    write(root, "docs/notes.md", "ignored\n")
    for idx in range(5):
        write(root, f"src/domains/big{idx}.py", "\n".join(f"x{n} = {n}" for n in range(185)) + "\n")
    write(root, "src/kernel/ports.py", "a = 0\n")
    write(root, "src/domains/cli.py", "b = 0\n")
    commit(root, "chore: seed")

    assert drift.proposals(root) != []

    for step in range(1, 6):
        write(root, "src/kernel/ports.py", f"a = {step}\n")
        write(root, "src/domains/cli.py", f"b = {step}\n")
        commit(root, f"feat: step {step}")

    props = drift.proposals(root)
    assert len(props) == 1
    assert "co-change `src/domains/cli.py` <-> `src/kernel/ports.py`" in props[0]
    assert "hotspot `src/kernel/ports.py`" in props[0]
    assert "file-cap crowding (5/7 files near 200-line limit)" in props[0]

    capsys.readouterr()
    assert drift.main(["drift.py", "--root", str(root), "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["commits"] == 6
    assert payload["crowding"]["crowded"] == 5
    assert payload["proposal"] is not None

    capsys.readouterr()
    assert drift.main(["drift.py", "--root", str(root)]) == 0
    assert "structural-drift tripwire" in capsys.readouterr().out

    capsys.readouterr()
    assert route.decline(root, drift.EVENT) == 0
    assert "snoozed" in capsys.readouterr().out
    assert drift.proposals(root) == []

    capsys.readouterr()
    assert route.decline(root, drift.EVENT) == 2
    assert "nothing to decline" in capsys.readouterr().out
    assert drift.main(["drift.py", "--root", str(root)]) == 0
    assert "drift: clean" in capsys.readouterr().out


def test_decline_ignores_malformed_rows_and_retriggers_when_worsened(tmp_path: Path) -> None:
    root = repository(tmp_path / "repo")
    write(root, "docs/process/binding.md", BINDING_WITH_PARTS)
    for step in range(1, 7):
        write(root, "src/kernel/ports.py", f"a = {step}\n")
        write(root, "src/domains/cli.py", f"b = {step}\n")
        commit(root, f"feat: step {step}")
    assert route.decline(root, drift.EVENT) == 0
    events_file = root / ".ratchet/events.tsv"
    events_file.write_text(
        events_file.read_text(encoding="utf-8")
        + "2026-12-03\tdeployed\tfly.toml\tdeclined\n"
        + "2026-12-03\tdrift\tbad_no_equals\tdeclined\n"
        + "2026-12-03\tdrift\thotspot:src/kernel/ports.py=1\tdeclined\n",
        encoding="utf-8",
    )
    assert drift.declined_scores(root)["hotspot:src/kernel/ports.py"] == 6
    write(root, "src/kernel/ports.py", "a = 99\n")
    write(root, "src/domains/cli.py", "b = 99\n")
    commit(root, "feat: worsen hotspot")
    assert len(drift.proposals(root)) == 1
    assert route.decline(root, drift.EVENT) == 0


def test_measure_handles_binary_file_and_no_limit(tmp_path: Path) -> None:
    root = repository(tmp_path / "repo")
    write(root, "docs/process/binding.md", BINDING_WITH_PARTS)
    (root / "src/kernel").mkdir(parents=True, exist_ok=True)
    (root / "src/kernel/blob.bin").write_bytes(b"\xff\xfe\x00\x01")
    commit(root, "feat: add binary blob")
    report = drift.measure(root)
    assert report.crowding is None
    assert report.signals() == {}

    no_limit = repository(tmp_path / "no-limit")
    write(no_limit, "src/a.py", "x = 1\n")
    commit(no_limit, "feat: add a")
    assert drift.measure(no_limit).crowding is None

    partial_report = drift.Report(
        commits=10,
        cochanges=(drift.CoChange("a.py", "b.py", 5, 10),),
        hotspots=(drift.Hotspot("a.py", 6, 10),),
        crowding=drift.Crowding(5, 10, 400),
    )
    only_crowding = drift.format_proposal(partial_report, {"crowding": 5})
    assert only_crowding is not None
    assert "file-cap crowding" in only_crowding
    assert "co-change" not in only_crowding
    assert "hotspot" not in only_crowding


def test_events_log_aligns_header_reads_legacy_answer_and_locks_concurrent_appends(
    tmp_path: Path,
) -> None:
    assert route.EVENTS_HEADER == drift.EVENTS_HEADER == "date\tevent\tsign\tstatus"
    root = repository(tmp_path / "repo")
    write(
        root,
        ".ratchet/events.tsv",
        "date\tevent\tsign\tanswer\n"
        "2026-12-03\tdrift\thotspot:a.py=5\tdeclined\n"
        "2026-12-03\tdeployed\tfly.toml\tdeclined\n",
    )
    assert drift.declined_scores(root) == {"hotspot:a.py": 5}
    assert route.declined_signs(root) == {("drift", "hotspot:a.py=5"), ("deployed", "fly.toml")}

    headerless = repository(tmp_path / "headerless")
    write(headerless, ".ratchet/events.tsv", "2026-12-03\tdrift\thotspot:b.py=7\tdeclined\n")
    assert drift.declined_scores(headerless) == {"hotspot:b.py": 7}

    fresh = repository(tmp_path / "fresh")
    drift.append_events(fresh, ["2026-12-03\tdeployed\ta\tdeclined"])
    drift.append_events(fresh, ["2026-12-03\tdeployed\tb\tdeclined"])
    lines = (fresh / ".ratchet/events.tsv").read_text(encoding="utf-8").splitlines()
    assert lines == [
        "date\tevent\tsign\tstatus",
        "2026-12-03\tdeployed\ta\tdeclined",
        "2026-12-03\tdeployed\tb\tdeclined",
    ]
