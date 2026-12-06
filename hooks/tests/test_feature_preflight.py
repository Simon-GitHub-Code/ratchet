import functools
import json
import os
import posixpath
import subprocess
import sys
from collections.abc import Callable, Sequence
from dataclasses import asdict
from pathlib import Path

import pytest

import drain
import feature_preflight as preflight
import owed
import publish_check
import queue_notes
import route
import run_time
import split
from tests.repos import git, install_hooks, repository, snapshot, write

Out = pytest.CaptureFixture[str]
Gh = Callable[[Sequence[str]], str | None]
TICKET = ".scratch/f/issues/01-t.md"
CONJECTURE = (
    "\n\n## Conjecture\n\nParse the ticket once in a script; the refuter is a green run on a"
    " ticket without a label. Alternatives: an agent reads it (killed: it spawns first).\n"
)
RECORD = """# Triage Labels

| Label in mattpocock/skills | Label in our tracker | Meaning |
| --- | --- | --- |
| `needs-triage` | `needs-triage` | Maintainer needs to evaluate this issue |
| `ready-for-agent` | `agent:ready` | Fully specified, ready for an AFK agent |
"""


def issue(
    *,
    body: str = "## What to build\n\nA thing." + CONJECTURE,
    labels: tuple[str, ...] = ("agent:ready",),
    state: str = "OPEN",
) -> str:
    return json.dumps(
        {
            "number": 4,
            "title": "Feature input: use the tracker ticket!",
            "body": body,
            "labels": [{"name": name} for name in labels],
            "state": state,
        }
    )


class FakeGh:
    def __init__(self, output: str | None) -> None:
        self.output = output
        self.calls: list[Sequence[str]] = []

    def __call__(self, args: Sequence[str]) -> str | None:
        self.calls.append(args)
        return self.output


def gh_returning(output: str | None) -> FakeGh:
    return FakeGh(output)


def run(
    root: Path,
    ref: str,
    gh: Gh | None = None,
    *,
    base: str = "main",
    branch: str | None = None,
) -> preflight.Report:
    runner = gh_returning(None) if gh is None else gh
    return preflight.preflight(ref, root, base=base, branch=branch, gh=runner)


def checks(report: preflight.Report) -> list[str]:
    return [failure.check for failure in report.failures]


def test_a_labelled_open_ticket_with_a_conjecture_on_a_clean_tree_is_green(tmp_path: Path) -> None:
    root = repository(tmp_path, {"docs/agents/triage-labels.md": RECORD})
    gh = gh_returning(issue())
    report = run(root, "#4", gh)
    assert report.ok
    assert report.failures == []
    assert gh.calls == [["issue", "view", "4", "--json", "number,title,body,labels,state"]]
    assert (report.number, report.slug) == (4, "feature-input-use-the-tracker-ticket")
    assert report.branch == "feature/4-feature-input-use-the-tracker-ticket"
    assert report.label == "agent:ready"


def test_without_a_record_the_role_name_is_the_label(tmp_path: Path) -> None:
    root = repository(tmp_path)
    assert checks(run(root, "4", gh_returning(issue()))) == ["label"]
    assert run(root, "4", gh_returning(issue(labels=("ready-for-agent",)))).ok


def test_each_missing_piece_names_what_produces_it(tmp_path: Path) -> None:
    root = repository(tmp_path, {"docs/agents/triage-labels.md": RECORD})
    report = run(root, "4", gh_returning(issue(body="## What to build\n\nA thing.\n", labels=())))
    assert checks(report) == ["conjecture", "label"]
    assert "owner adds `## Conjecture`" in report.failures[0].produce
    assert report.failures[1].produce == preflight.produce_for("label")
    assert "labels: []" in report.failures[1].detail
    closed = run(root, "4", gh_returning(issue(state="CLOSED")))
    assert checks(closed) == ["open"]


@pytest.mark.parametrize(
    "body",
    [
        "## Conjecture\n\nTBD\n",
        "## Conjecture\n\n<the approach, its refuter, the alternatives>\n",
        "## Conjecture\n\nShort.\n\n## Next\n\nA long enough body under another heading.\n",
        "## Conjecture\n",
        "## Conjecture\n\n## Acceptance criteria\n\nSomething long enough to pass on its own.\n",
    ],
)
def test_a_placeholder_conjecture_is_no_conjecture(tmp_path: Path, body: str) -> None:
    root = repository(tmp_path)
    report = run(root, "4", gh_returning(issue(body=body, labels=("ready-for-agent",))))
    assert checks(report) == ["conjecture"]
    assert "states no conjecture" in report.failures[0].detail


class ParentGh:
    def __init__(self, ticket: str, parent: str | None) -> None:
        self.ticket, self.parent = ticket, parent
        self.calls: list[Sequence[str]] = []

    def __call__(self, args: Sequence[str]) -> str | None:
        self.calls.append(args)
        return self.parent if args[2] == "12" else self.ticket


SPEC_URL = "https://example.com/o/r/blob/main/docs/spec.md"


def spec(body: str) -> str:
    return json.dumps(
        {"number": 12, "title": "The spec", "body": body, "labels": [], "state": "OPEN"}
    )


@pytest.mark.parametrize(
    ("line", "parent"),
    [
        ("Parent: 02-b.md", ".scratch/f/issues/02-b.md"),
        ("Parent: ./02-b.md", ".scratch/f/issues/02-b.md"),
        ("Parent: `../spec.md`", ".scratch/f/spec.md"),
        ("Parent: ../../g/./spec.md", ".scratch/g/spec.md"),
        ("Parent: 02", "02"),
        ("Parent: #2", "#2"),
        (f"Parent: {SPEC_URL}", SPEC_URL),
    ],
)
def test_a_parent_line_reads_a_path_before_a_number(line: str, parent: str) -> None:
    assert preflight.local_ticket(TICKET, f"# T\n\n{line}\n").parent == parent


def test_a_forge_tickets_parent_is_kept_as_written_unless_it_is_a_path(tmp_path: Path) -> None:
    for index, (line, parent) in enumerate(
        (
            (SPEC_URL, SPEC_URL),
            ("#12", "#12"),
            ("12", "12"),
            ("docs/specs/./notes.md", "docs/specs/notes.md"),
        )
    ):
        child = issue(body=f"**Parent:** {line}\n\n## What to build\n\nA slice.\n" + CONJECTURE)
        report = run(repository(tmp_path / str(index)), "4", gh_returning(child))
        assert report.parent == parent, line


def test_a_ticket_inherits_the_conjecture_of_its_parent_spec(tmp_path: Path) -> None:
    root = repository(tmp_path)
    child = issue(
        body="**Parent:** #12\n\n## What to build\n\nA slice.\n", labels=("ready-for-agent",)
    )
    gh = ParentGh(child, spec("## Solution\n\nX." + CONJECTURE))
    report = run(root, "4", gh)
    assert report.ok, report.failures
    assert gh.calls[1][2] == "12"
    for parent, detail in [
        (None, "its parent #12 was not found"),
        (spec("## Solution\n\nNo conjecture here.\n"), "its parent #12 states none"),
        (spec("## Conjecture\n\nTBD\n"), "its parent #12 states none"),
    ]:
        failed = run(root, "4", ParentGh(child, parent))
        assert checks(failed) == ["conjecture"]
        assert detail in failed.failures[0].detail
    orphan = run(
        root, "4", gh_returning(issue(body="## What to build\n\nX.\n", labels=("ready-for-agent",)))
    )
    assert "names no parent" in orphan.failures[0].detail


def test_a_local_ticket_inherits_from_the_spec_beside_it(tmp_path: Path) -> None:
    files = {
        ".scratch/f/spec.md": "# F\n\n## Solution\n\nX." + CONJECTURE,
        ".scratch/f/issues/01-a.md": (
            "# 01: A\n\n**Parent:** `../spec.md`\n\n**Status:** `ready-for-agent`\n\nBody.\n"
        ),
        ".scratch/f/issues/02-b.md": "# 02: B\n\nParent: nowhere.md\n\nStatus: ready-for-agent\n",
    }
    root = repository(tmp_path, files)
    assert run(root, ".scratch/f/issues/01-a.md").ok
    assert run(root, "./.scratch/f/issues/01-a.md").ok
    missing = run(root, ".scratch/f/issues/02-b.md")
    assert "its parent .scratch/f/issues/nowhere.md was not found" in missing.failures[0].detail
    assert preflight.local_ticket("4", "Parent: spec.md\n").parent == "spec.md"


def test_a_conjecture_under_a_deeper_heading_still_counts(tmp_path: Path) -> None:
    root = repository(tmp_path)
    body = "## Conjecture\n\n### Approach\n\nA stated approach with its refuter, long enough.\n"
    assert run(root, "4", gh_returning(issue(body=body, labels=("ready-for-agent",)))).ok


@pytest.mark.parametrize("output", [None, "not json", "[]", '{"labels": "x", "state": "open"}'])
def test_an_unreadable_ticket_is_a_missing_ticket(tmp_path: Path, output: str | None) -> None:
    root = repository(tmp_path)
    report = run(root, "4", gh_returning(output))
    if output == '{"labels": "x", "state": "open"}':
        assert checks(report) == ["conjecture", "label"]
        assert report.slug == "ticket-4"
    else:
        assert checks(report) == ["ticket"]


def test_a_ref_that_is_neither_a_number_nor_a_file_asks_nothing_of_gh(tmp_path: Path) -> None:
    root = repository(tmp_path)
    gh = gh_returning(issue())
    assert checks(run(root, "docs/nowhere.md", gh)) == ["ticket"]
    assert gh.calls == []


def test_a_local_ticket_file_is_read_in_place(tmp_path: Path) -> None:
    text = (
        "# 02: Add the preflight\n\n**Status:** `ready-for-agent`\n\n## What to build\n\nX."
        + CONJECTURE
    )
    root = repository(tmp_path, {".scratch/x/issues/02-add-the-preflight.md": text})
    gh = gh_returning(None)
    report = run(root, ".scratch/x/issues/02-add-the-preflight.md", gh)
    assert report.ok, report.failures
    assert gh.calls == []
    assert (report.number, report.title) == (2, "Add the preflight")
    assert report.branch == "feature/2-add-the-preflight"


def test_a_local_ticket_without_heading_number_or_status(tmp_path: Path) -> None:
    root = repository(tmp_path, {".scratch/f/issues/idea.md": "Just prose." + CONJECTURE})
    report = run(root, ".scratch/f/issues/idea.md")
    assert checks(report) == ["label"]
    assert (report.number, report.title, report.branch) == (None, "idea", "feature/idea")
    (tmp_path / "b").mkdir()
    done = repository(tmp_path / "b", {TICKET: "# T\n\nStatus: done" + CONJECTURE})
    assert checks(run(done, TICKET)) == ["open", "label"]


ASTRAY = [
    "t.md",
    "notes/idea.md",
    ".scratch/f/ticket.md",
    ".scratch/f/spec.md",
    ".scratch/f/issues/sub/07.md",
    ".scratch/f/issues/07.txt",
    "docs/.scratch/f/issues/07.md",
]


@pytest.mark.parametrize(
    "ref", [*ASTRAY, ".scratch/f/issues/../ticket.md", ".scratch/f/issues/linked.md"]
)
def test_a_local_ticket_is_only_a_file_the_guard_asks_about(tmp_path: Path, ref: str) -> None:
    text = "# T\n\nStatus: ready-for-agent" + CONJECTURE
    root = repository(tmp_path, dict.fromkeys([TICKET, *ASTRAY], text))
    (root / ".scratch/f/issues/linked.md").symlink_to(root / "notes/idea.md")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "link")
    assert run(root, TICKET).ok
    report = run(root, ref)
    assert checks(report) == ["ticket"]
    assert ".scratch/<feature>/issues/<name>.md" in report.failures[0].detail


def test_a_ticket_outside_the_checkout_is_refused(tmp_path: Path) -> None:
    root = repository(tmp_path / "repo")
    write(tmp_path, "elsewhere.md", "# T\n\nStatus: ready-for-agent" + CONJECTURE)
    for ref in ("../elsewhere.md", str(tmp_path / "elsewhere.md")):
        assert checks(run(root, ref)) == ["ticket"]


def test_a_ticket_with_a_second_name_is_refused(tmp_path: Path) -> None:
    root = repository(tmp_path, {TICKET: "# T\n\nStatus: ready-for-agent" + CONJECTURE})
    (root / "notes.md").hardlink_to(root / TICKET)
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "link")
    report = run(root, TICKET)
    assert checks(report) == ["ticket"]
    assert "no second name" in report.failures[0].detail


def test_the_record_is_read_defensively(tmp_path: Path) -> None:
    for record, expected in [
        ("| Role | Label |\n| --- | --- |\n| ready-for-agent | x |\n", "ready-for-agent"),
        (
            RECORD.replace("| `agent:ready` | Fully specified, ready for an AFK agent |", ""),
            "ready-for-agent",
        ),
        (RECORD.replace("`agent:ready`", ""), "ready-for-agent"),
        ("prose only\n", "ready-for-agent"),
        (RECORD, "agent:ready"),
    ]:
        root = tmp_path / str(abs(hash(record)))
        write(root, "docs/agents/triage-labels.md", record)
        assert preflight.ready_label(root) == expected, record
    assert preflight.ready_label(tmp_path / "nowhere") == "ready-for-agent"


def test_the_checkout_must_be_clean_and_on_the_branch(tmp_path: Path) -> None:
    root = repository(tmp_path, {"docs/agents/triage-labels.md": RECORD})
    gh = gh_returning(issue())
    write(root, "src/x.py", "x = 1\n")
    report = run(root, "4", gh)
    assert checks(report) == ["clean"]
    assert "src/x.py" in report.failures[0].detail
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "x")
    assert checks(run(root, "4", gh, branch="feature/4-x")) == ["branch"]
    git(root, "switch", "-q", "-c", "feature/4-x")
    assert run(root, "4", gh, branch="feature/4-x").ok
    assert checks(run(root, "4", gh, base="feature/4-x", branch="feature/4-x")) == ["branch"]
    assert checks(run(root, "4", gh, base="main", branch="main"))[0] == "branch"
    git(root, "switch", "-q", "-c", "feat/other-312")
    mismatch = run(root, "4", gh, branch="feat/other-312")
    assert checks(mismatch) == ["branch"]
    assert "does not name ticket #4" in mismatch.failures[0].detail
    assert mismatch.start is None
    assert run_time.stamps(root)["branch"] == "feature/4-x"
    other_note = queue_notes.feature_start_path(root, "feat/other-312")
    assert other_note is None or not other_note.exists()
    unnumbered = ".scratch/f/issues/plain.md"
    write(
        root,
        unnumbered,
        f"---\nlabels: [ready-for-agent]\n---\n\n# Plain\n\n{CONJECTURE}\n{OPERABILITY}\n",
    )
    git(root, "add", unnumbered)
    git(root, "commit", "-q", "-m", "add unnumbered ticket")
    assert "branch" not in checks(run(root, unnumbered, gh, branch="feat/other-312"))


def test_on_its_branch_the_report_carries_the_start_the_publish_check_reads(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(tmp_path, {"docs/agents/triage-labels.md": RECORD})
    gh = gh_returning(issue())
    assert run(root, "4", gh).start is None
    assert run_time.stamps(root) == {}
    git(root, "switch", "-q", "-c", "feature/4-x")
    report = run(root, "4", gh, branch="feature/4-x")
    head = git(root, "rev-parse", "HEAD").strip()
    assert report.start == publish_check.Start("feature/4-x", head, None)
    assert run_time.stamps(root)["branch"] == "feature/4-x"
    saved = tmp_path / "start.json"
    saved.write_text(json.dumps(asdict(report)), encoding="utf-8")
    assert publish_check.read_start(saved) == report.start
    publish_check.result_path(saved).write_text(
        json.dumps(
            {
                "criticFindingsByRound": [],
                "unresolvedBlockingFindings": [],
                "reviewIssues": [],
                "reviewIssuesByRound": [],
            }
        ),
        encoding="utf-8",
    )
    assert publish_check.main(["publish_check.py", str(saved), "--root", str(root)]) == 0
    write(root, "src/x.py", "x = 1\n")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "a role commits")
    capsys.readouterr()
    assert publish_check.main(["publish_check.py", str(saved), "--root", str(root)]) == 1
    assert "a role committed" in capsys.readouterr().out


def test_a_forge_that_cannot_be_read_turns_the_start_red(tmp_path: Path) -> None:
    root = repository(tmp_path, {"docs/agents/triage-labels.md": RECORD})
    git(root, "switch", "-q", "-c", "feature/4-x")
    git(root, "remote", "add", "origin", str(tmp_path / "nowhere"))
    report = run(root, "4", gh_returning(issue()), branch="feature/4-x")
    assert checks(report) == ["start"]
    assert report.start is None
    assert run_time.stamps(root) == {}


def test_outside_a_checkout_the_tree_cannot_be_clean(tmp_path: Path) -> None:
    report = run(tmp_path, "4", gh_returning(issue(labels=("ready-for-agent",))), branch="x")
    assert checks(report) == ["clean"]
    assert "not a git checkout" in report.failures[0].detail


def test_slugs_are_kebab_case_and_bounded() -> None:
    assert preflight.slug_of("  Hello, World! ", 1) == "hello-world"
    assert preflight.slug_of("x" * 60, 1) == "x" * 40
    assert preflight.slug_of("a" * 39 + "-b", 1) == "a" * 39
    assert (
        preflight.slug_of("Walking skeleton: an empty page that builds and serves", 2)
        == "walking-skeleton-an-empty-page-that"
    ), "a word the width cuts is dropped whole"
    assert preflight.slug_of("", 7) == "ticket-7"
    assert preflight.slug_of("!!!", None) == "feature"


def test_run_gh_returns_stdout_on_success_and_none_otherwise(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fake_run(argv: list[str], **_: object) -> subprocess.CompletedProcess[str]:
        assert argv[:2] == ["gh", "issue"]
        return subprocess.CompletedProcess(argv, 1 if "fail" in argv else 0, stdout="{}", stderr="")

    monkeypatch.setattr(subprocess, "run", fake_run)
    assert preflight.run_gh(["issue", "view"]) == "{}"
    assert preflight.run_gh(["issue", "fail"]) is None

    def missing(argv: list[str], **_: object) -> subprocess.CompletedProcess[str]:
        raise FileNotFoundError(argv[0])

    monkeypatch.setattr(subprocess, "run", missing)
    assert preflight.run_gh(["issue", "view"]) is None


def test_main_prints_json_and_the_verdict(
    tmp_path: Path, capsys: Out, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = repository(tmp_path, {TICKET: "# T\n\nStatus: ready-for-agent" + CONJECTURE})
    assert preflight.main(["preflight", TICKET, "--root", str(root)]) == 0
    out, err = capsys.readouterr()
    assert json.loads(out)["ok"] is True
    assert err.strip() == "preflight: green"
    monkeypatch.setattr(preflight, "run_gh", gh_returning(None))
    assert preflight.main(["preflight", "9", "--root", str(root), "--branch", "main"]) == 1
    out, err = capsys.readouterr()
    assert [f["check"] for f in json.loads(out)["failures"]] == ["ticket", "branch"]
    assert "preflight: ticket: 9: no such ticket" in err
    assert f"produce: {preflight.produce_for('ticket')}" in err
    assert err.rstrip().endswith("preflight: red")


def test_a_parent_section_names_the_spec_as_to_tickets_writes_it(tmp_path: Path) -> None:
    root = repository(tmp_path)
    for body in ("## Parent\n\n#12\n", "## Parent\n\nhttps://github.com/o/r/issues/12\n"):
        child = issue(body=body + "\n## What to build\n\nA slice.\n", labels=("ready-for-agent",))
        report = run(root, "4", ParentGh(child, spec("## Solution\n\nX." + CONJECTURE)))
        assert report.ok, report.failures


def test_a_local_ticket_inherits_from_its_feature_spec_without_naming_it(tmp_path: Path) -> None:
    files = {
        ".scratch/f/spec.md": "# F\n\n## Solution\n\nX." + CONJECTURE,
        ".scratch/f/issues/01-a.md": "# 01: A\n\n**Status:** ready-for-agent\n\nBody.\n",
        ".scratch/g/issues/01-b.md": "# 01: B\n\nStatus: ready-for-agent\n",
    }
    root = repository(tmp_path, files)
    assert run(root, ".scratch/f/issues/01-a.md").ok
    assert "names no parent" in run(root, ".scratch/g/issues/01-b.md").failures[0].detail


def test_an_open_blocker_holds_the_ticket_back(tmp_path: Path) -> None:
    ready = "Status: ready-for-agent" + CONJECTURE
    files = {
        ".scratch/f/issues/01-a.md": "# 01: A\n\nStatus: ready-for-human\n",
        ".scratch/f/issues/02-b.md": "# 02: B\n\nStatus: resolved\n",
        ".scratch/f/issues/03-c.md": "# 03: C\n\n**Blocked by:** 01 (A), 02 (B)\n\n" + ready,
        ".scratch/f/issues/04-d.md": "# 04: D\n\nBlocked by: 02-b.md\n\n" + ready,
        ".scratch/f/issues/05-e.md": "# 05: E\n\nBlocked by: None (can start now)\n\n" + ready,
        ".scratch/f/issues/06-f.md": "# 06: F\n\nBlocked by: 09\n\n" + ready,
    }
    root = repository(tmp_path, files)
    held = run(root, ".scratch/f/issues/03-c.md")
    assert checks(held) == ["blocked"]
    assert "01-a.md is still open" in held.failures[0].detail
    assert run(root, ".scratch/f/issues/04-d.md").ok
    assert run(root, ".scratch/f/issues/05-e.md").ok
    assert "blocker 09 was not found" in run(root, ".scratch/f/issues/06-f.md").failures[0].detail


def test_a_forge_ticket_is_held_by_an_open_blocking_issue(tmp_path: Path) -> None:
    root = repository(tmp_path)
    child = issue(
        body="## Blocked by\n\n- #12 Log 2 brews\n" + CONJECTURE, labels=("ready-for-agent",)
    )
    for state, expected in (("OPEN", ["blocked"]), ("CLOSED", [])):
        blocker = json.dumps({"number": 12, "title": "B", "body": "", "labels": [], "state": state})
        assert checks(run(root, "4", ParentGh(child, blocker))) == expected


def test_a_bare_number_in_a_forge_tickets_blocked_by_is_part_of_a_title_and_holds_nothing(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path)
    child = issue(
        body="## Blocked by\n\n- Log 12 brews\n" + CONJECTURE, labels=("ready-for-agent",)
    )
    blocker = json.dumps({"number": 12, "title": "B", "body": "", "labels": [], "state": "OPEN"})
    assert checks(run(root, "4", ParentGh(child, blocker))) == []


def test_with_no_tracker_a_number_two_local_tickets_start_names_neither(tmp_path: Path) -> None:
    ready = "Status: ready-for-agent" + CONJECTURE
    files = {
        ".scratch/a/issues/01-first.md": "# 01: First\n\n" + ready,
        ".scratch/b/issues/01-second.md": "# 01: Second\n\n" + ready,
    }
    root = repository(tmp_path, files)
    assert checks(run(root, "01")) == ["ticket"]


def test_an_adopted_repository_without_commit_hooks_is_red_with_the_repair(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": "# Binding\n"})
    report = run(root, "4", gh_returning(issue(labels=("ready-for-agent",))))
    assert checks(report) == ["hooks"]
    assert "a commit here would skip tier 0" in report.failures[0].detail
    assert report.failures[0].produce.startswith("run `python3 ")
    assert "hooks_install.py" in report.failures[0].produce
    git(root, "config", "core.hooksPath", str(tmp_path / "elsewhere"))
    owners = run(root, "4", gh_returning(issue(labels=("ready-for-agent",))))
    assert owners.failures[0].produce.startswith("the owner: run `git config --unset")
    git(root, "config", "--unset", "core.hooksPath")
    install_hooks(root)
    assert run(root, "4", gh_returning(issue(labels=("ready-for-agent",)))).ok


OPERABILITY = (
    "\n## Operability\n\n- Flag: `notes-list`, off by default\n"
    "- **Signal:** a span per request, `notes.list`\n"
    "- Load: the list route joins the load smoke\n"
    "* security: one read route and no new input\n"
)
BODY = "## What to build\n\nA thing." + CONJECTURE


def adopted(
    tmp_path: Path,
    types: str,
    body: str,
    *,
    gh: Gh | None = None,
    extra: tuple[str, str] = ("- Life events: deployed\n", ""),
) -> preflight.Report:
    life, rows = extra
    binding = f"# Binding\n\n{life}\n## Gates\n\n- Application types: {types}\n{rows}"
    root = repository(tmp_path, {"docs/process/binding.md": binding})
    install_hooks(root)
    return run(root, "4", gh or gh_returning(issue(body=body, labels=("ready-for-agent",))))


def test_a_ticket_of_a_service_says_how_it_is_operated(tmp_path: Path) -> None:
    assert adopted(tmp_path / "said", "service", BODY + OPERABILITY).ok
    silent = adopted(tmp_path / "silent", "service", BODY)
    assert checks(silent) == ["operability"]
    assert silent.failures[0].detail == (
        "4: `## Operability` lacks `Flag:` (the flag the behaviour ships behind), `Signal:` (the"
        " span, metric or log that shows it working), `Load:` (the route or input the load gates"
        " gain), `Security:` (the surface it adds: routes, inputs, who may call); write each, or"
        " `none` and why"
    )
    assert "`/ratchet:conjecture <ticket>` writes" in silent.failures[0].produce


@pytest.mark.parametrize(
    ("old", "new"),
    [
        ("- Load: the list route joins the load smoke\n", ""),
        ("the list route joins the load smoke", ""),
        ("the list route joins the load smoke", "none"),
    ],
)
def test_a_line_that_says_nothing_is_a_missing_line(tmp_path: Path, old: str, new: str) -> None:
    report = adopted(tmp_path, "service", BODY + OPERABILITY.replace(old, new))
    assert checks(report) == ["operability"]
    assert report.failures[0].detail == (
        "4: `## Operability` lacks `Load:` (the route or input the load gates gain); write each,"
        " or `none` and why"
    )


@pytest.mark.parametrize(
    ("new", "cause"),
    [
        ("<the scenario>", "only the placeholder `<the scenario>`"),
        ("`<route>`, <input>.", "only the placeholder `<route>`"),
        ("the route or input the load gates gain", "the template's own words"),
    ],
)
def test_a_line_still_holding_the_template_says_so(tmp_path: Path, new: str, cause: str) -> None:
    body = BODY + OPERABILITY.replace("the list route joins the load smoke", new)
    report = adopted(tmp_path, "service", body)
    assert checks(report) == ["operability"]
    assert report.failures[0].detail == (
        f"4: `## Operability` has `Load:` with {cause}; write each, or `none` and why"
    )


def test_angle_brackets_in_real_text_are_not_a_placeholder(tmp_path: Path) -> None:
    said = (
        "\n## Operability\n\n- Flag: `notes`, default off\n"
        "- Signal: each route gets the span `<METHOD> <route template>` (`PUT /notes/{key}`)\n"
        "- Load: one scenario per route under `tests/load/`\n"
        '- Security: the JSON body `{"text": "<string>"}` of at most 65,536 bytes\n'
    )
    assert adopted(tmp_path / "said", "service", BODY + said).ok
    gap = said.replace("- Load: one scenario per route under `tests/load/`\n", "")
    gap = gap.replace("`notes`, default off", "<flag>")
    report = adopted(tmp_path / "gap", "service", BODY + gap)
    assert report.failures[0].detail == (
        "4: `## Operability` lacks `Load:` (the route or input the load gates gain); has `Flag:`"
        " with only the placeholder `<flag>`; write each, or `none` and why"
    )


def test_a_conjecture_may_quote_angle_brackets() -> None:
    assert preflight.states_a_conjecture(
        "Every route gets the span `<METHOD> <route template>`; refuted by a route without one."
    )
    assert not preflight.states_a_conjecture("<the approach>  <its refuter>, <alternatives>")


def test_a_line_is_asked_only_of_the_types_its_question_is_asked_of(tmp_path: Path) -> None:
    assert adopted(tmp_path / "library", "library", BODY).ok
    assert adopted(tmp_path / "untyped", "", BODY).ok
    cli = adopted(tmp_path / "cli", "cli", BODY)
    assert "lacks `Flag:` (the flag the behaviour ships behind); write" in cli.failures[0].detail
    said = BODY + "\n## Operability\n\n- Flag: none: the command only reads\n"
    assert adopted(tmp_path / "said", "cli", said).ok
    both = adopted(tmp_path / "both", "library, web-ui", BODY)
    assert "`Flag:`" in both.failures[0].detail
    assert "`Security:`" in both.failures[0].detail
    assert "`Load:`" not in both.failures[0].detail


def test_a_ticket_inherits_the_operability_of_its_parent_spec(tmp_path: Path) -> None:
    child = issue(body="**Parent:** #12\n\n## What to build\n\nA slice.\n")
    child = child.replace("agent:ready", "ready-for-agent")
    whole = ParentGh(child, spec("## Solution\n\nX." + CONJECTURE + OPERABILITY))
    assert adopted(tmp_path / "whole", "service", "", gh=whole).ok
    for name, parent in (("bare", spec("## Solution\n\nX." + CONJECTURE)), ("gone", None)):
        report = adopted(tmp_path / name, "service", "", gh=ParentGh(child, parent))
        assert "operability" in checks(report), name
        assert "4: `## Operability` lacks `Flag:`" in report.failures[-1].detail
    gone = adopted(tmp_path / "unread", "service", "", gh=ParentGh(child, None))
    assert "; its parent #12 could not be read; write each" in gone.failures[-1].detail


def test_a_repository_that_is_not_adopted_is_not_asked_for_hooks(tmp_path: Path) -> None:
    root = repository(tmp_path)
    assert run(root, "4", gh_returning(issue(labels=("ready-for-agent",)))).ok


LIVE = "- Life events: deployed\n"
FLAGGED = "\n## Operability\n\n- Flag: `notes`, default off\n"


def events(names: str) -> tuple[str, str]:
    return f"- Life events: {names}\n", ""


def row(question: str, tool: str) -> str:
    return f"\n| {question} | {tool} |\n"


def test_a_line_whose_row_waits_is_not_yet_asked(tmp_path: Path) -> None:
    gates = row("telemetry emitted", "later: code:entry-point") + row("load smoke", "`later: x`")
    report = adopted(tmp_path / "waits", "service", BODY, extra=(LIVE, gates))
    assert report.failures[0].detail == (
        "4: `## Operability` lacks `Flag:` (the flag the behaviour ships behind), `Security:` (the"
        " surface it adds: routes, inputs, who may call); write each, or `none` and why"
    )
    bound = row("telemetry emitted", "otel") + row("load smoke", "k6")
    asked = adopted(tmp_path / "bound", "service", BODY, extra=(LIVE, bound))
    assert "`Signal:`" in asked.failures[0].detail
    assert "`Load:`" in asked.failures[0].detail


def test_the_flag_line_is_asked_whatever_the_life_events_and_its_row(tmp_path: Path) -> None:
    for name, life in (
        ("young", "none"),
        ("other", "depended-on"),
        ("live", "irreplaceable-data, deployed"),
    ):
        report = adopted(tmp_path / name, "cli", BODY, extra=events(life))
        assert "lacks `Flag:`" in report.failures[0].detail, name
    unlined = adopted(tmp_path / "unlined", "cli", BODY, extra=("", ""))
    assert "lacks `Flag:`" in unlined.failures[0].detail
    waiting = row("changed flags off and on", "later: code:entry-point")
    held = adopted(tmp_path / "held", "cli", BODY, extra=(LIVE, waiting))
    assert "lacks `Flag:`" in held.failures[0].detail
    assert adopted(tmp_path / "said", "cli", BODY + FLAGGED, extra=events("none")).ok


LACKS_FLAG = (
    "4: `## Operability` lacks `Flag:` (the flag the behaviour ships behind); write each, or"
    " `none` and why"
)


@pytest.mark.parametrize(
    "bare",
    [
        "none",
        "NONE",
        "`none`",
        "**none**",
        "- none",
        "_none_",
        "`none`.",
        "**none**:",
        "none -",
        "none \u2014",
        "none \u2013",
        "none!",
        "none?",
        "none\u2026",
        "(none)",
        "[none]",
        '"none"',
        "'none'",
        "> none",
        "1. none",
        "~~none~~",
        "none<br>",
        "none <br />",
        "none&nbsp;",
        "\u200bnone",
        "no\u200bne",
        "none\ufeff",
        "*",
        "none: none",
        "none: n/a",
        "none: -",
        "none \u2014 (none)",
    ],
)
def test_a_none_with_no_reason_is_refused_in_any_markup(tmp_path: Path, bare: str) -> None:
    report = adopted(tmp_path, "cli", BODY + f"\n## Operability\n\n- Flag: {bare}\n")
    assert [failure.detail for failure in report.failures] == [LACKS_FLAG]


@pytest.mark.parametrize(
    "given",
    [
        "none: the command only reads",
        "`none`: the command only reads",
        "**none**: the command only reads",
        "- none: the command only reads",
        "none, the command only reads",
        "none \u2014 the command only reads",
        "none - the command only reads",
        "none; the command only reads",
        "none (the command only reads)",
        "none because the command only reads",
        "`none` \u2014 the command only reads",
        "none: tbd",
        "nothing a user meets changes",
    ],
)
def test_a_none_with_a_reason_is_accepted_in_any_markup(tmp_path: Path, given: str) -> None:
    assert adopted(tmp_path, "cli", BODY + f"\n## Operability\n\n- Flag: {given}\n").ok


@pytest.mark.parametrize(
    "line",
    [
        "- Flag: `notes`, off until the owner switches it on",
        "- **Flag:** `notes`, off until the owner switches it on",
        "- **Flag**: `notes`, off until the owner switches it on",
        "* flag: `notes`, off until the owner switches it on",
        "Flag: `notes`, off until the owner switches it on",
    ],
)
def test_a_line_written_as_the_pages_show_it_is_read(tmp_path: Path, line: str) -> None:
    assert adopted(tmp_path, "cli", BODY + f"\n## Operability\n\n{line}\n").ok


@pytest.mark.parametrize(
    "prose",
    ["Flagged rows are red.", "**Flag** rows are red.", "- Flags `notes` stay off", "- Flags: one"],
)
def test_a_sentence_that_begins_with_the_name_is_not_the_line(tmp_path: Path, prose: str) -> None:
    report = adopted(tmp_path, "cli", BODY + f"\n## Operability\n\n{prose}\n")
    assert [failure.detail for failure in report.failures] == [LACKS_FLAG]


FLAG = "- Flag: `notes`, off until the owner switches it on\n"
SIGNAL = "- **Signal:** a span per request, `notes.list`\n"
LOAD = "- Load: the list route joins the load smoke\n"
SECURITY = "* security: one read route and no new input\n"
OPERATED = "## Operability\n\n"


def operated(tmp_path: Path, own: str, inherited: str) -> preflight.Report:
    binding = f"# Binding\n\n{LIVE}\n## Gates\n\n- Application types: service\n"
    files = {
        "docs/process/binding.md": binding,
        ".scratch/f/spec.md": f"# F\n\n## Solution\n\nX.{CONJECTURE}\n{OPERATED}{inherited}",
        TICKET: f"# 01: T\n\nStatus: ready-for-agent\n\nParent: ../spec.md\n\n{OPERATED}{own}",
    }
    root = repository(tmp_path, files)
    install_hooks(root)
    return run(root, TICKET)


def test_a_line_the_ticket_lacks_is_read_from_its_parent(tmp_path: Path) -> None:
    report = operated(tmp_path / "split", FLAG + SIGNAL, LOAD + SECURITY)
    assert report.ok, report.failures
    neither = operated(tmp_path / "neither", FLAG + SIGNAL, LOAD)
    assert [failure.detail for failure in neither.failures] == [
        (
            f"{TICKET}: `## Operability` lacks `Security:` (the surface it adds: routes, inputs,"
            " who may call); write each, or `none` and why"
        )
    ]


def test_a_ticket_that_lacks_the_flag_line_takes_its_specs(tmp_path: Path) -> None:
    rest = SIGNAL + LOAD + SECURITY
    assert operated(tmp_path / "said", rest, FLAG).ok
    for name, inherited in (("bare", "- Flag: none\n"), ("silent", "")):
        report = operated(tmp_path / name, rest, inherited)
        assert [failure.detail for failure in report.failures] == [
            (
                f"{TICKET}: `## Operability` lacks `Flag:` (the flag the behaviour ships behind);"
                " write each, or `none` and why"
            )
        ], name


def test_a_prose_line_is_not_the_line_its_spec_does_not_state(tmp_path: Path) -> None:
    report = operated(tmp_path, "Flagged rows are red.\n", SIGNAL + LOAD + SECURITY)
    assert [failure.detail for failure in report.failures] == [
        (
            f"{TICKET}: `## Operability` lacks `Flag:` (the flag the behaviour ships behind);"
            " write each, or `none` and why"
        )
    ]


def test_a_parent_that_cannot_be_read_is_named(tmp_path: Path) -> None:
    binding = f"# Binding\n\n{LIVE}\n## Gates\n\n- Application types: service\n"
    ticket = f"# 01: T\n\nStatus: ready-for-agent\n\nParent: ../nope.md\n{CONJECTURE}\n{OPERATED}"
    files = {"docs/process/binding.md": binding, TICKET: ticket + FLAG + SIGNAL}
    root = repository(tmp_path, files)
    install_hooks(root)
    assert [failure.detail for failure in run(root, TICKET).failures] == [
        (
            f"{TICKET}: `## Operability` lacks `Load:` (the route or input the load gates gain),"
            " `Security:` (the surface it adds: routes, inputs, who may call); its parent"
            " .scratch/f/nope.md could not be read; write each, or `none` and why"
        )
    ]


@pytest.mark.parametrize("line", ["Parent: ../../../../outside.md", "Parent: {absolute}"])
def test_a_parent_outside_the_repository_is_refused_and_not_read(tmp_path: Path, line: str) -> None:
    outside = tmp_path / "outside.md"
    outside.write_text(f"# O{CONJECTURE}\n{OPERATED}{FLAG}{SIGNAL}{LOAD}{SECURITY}")
    binding = f"# Binding\n\n{LIVE}\n## Gates\n\n- Application types: service\n"
    ticket = f"# 01: T\n\nStatus: ready-for-agent\n\n{line.format(absolute=outside)}\n\nBody.\n"
    root = repository(tmp_path / "repo", {"docs/process/binding.md": binding, TICKET: ticket})
    install_hooks(root)
    report = run(root, TICKET)
    named = "../outside.md" if ".." in line else str(outside)
    assert checks(report) == ["parent", "conjecture", "operability"]
    assert report.failures[0].detail == (
        f"{TICKET}: its parent {named} is outside the repository, so the preflight does not read it"
    )
    assert f"its parent {named} is outside the repository" in report.failures[1].detail
    assert f"its parent {named} is outside the repository" in report.failures[2].detail
    assert "not found" not in report.failures[1].detail
    assert "could not be read" not in report.failures[2].detail


UNRESOLVABLE = {
    "a NUL byte": "a\x00b.md",
    "a path longer than the system allows": "a/" * 2100 + "x.md",
    "a name longer than 255 bytes": "x" * 300 + ".md",
    "a symlink loop": "loop.md",
    "a path through a file": "docs/process/binding.md/x.md",
    "a lone surrogate": "\ud800.md",
}


@pytest.mark.parametrize("parent", UNRESOLVABLE.values(), ids=UNRESOLVABLE.keys())
def test_a_parent_the_check_cannot_resolve_is_refused_as_outside(
    tmp_path: Path, parent: str
) -> None:
    binding = f"# Binding\n\n{LIVE}\n## Gates\n\n- Application types: service\n"
    root = repository(tmp_path, {"docs/process/binding.md": binding})
    install_hooks(root)
    (root / "loop.md").symlink_to("loop.md")
    body = f"Parent: {parent}\n\n## What to build\n\nA slice.\n"
    gh = gh_returning(issue(body=body, labels=("ready-for-agent",)))
    report = run(root, "4", gh)
    assert report.failures[0].check == "parent"
    assert report.failures[0].detail == (
        f"4: its parent {parent} is outside the repository, so the preflight does not read it"
    )
    ticket = preflight.fetch("4", root, gh)
    assert ticket is not None
    assert ticket.parent == parent
    assert preflight.operability_failure(ticket, root, gh) is not None
    assert route.unstated(ticket, root, gh) == "states no conjecture"


def test_a_parent_that_leaves_the_repository_and_comes_back_is_named_from_its_root(
    tmp_path: Path,
) -> None:
    whole = FLAG + SIGNAL + LOAD + SECURITY
    binding = f"# Binding\n\n{LIVE}\n## Gates\n\n- Application types: service\n"
    ticket = "# 01: T\n\nStatus: ready-for-agent\n\nParent: ../../../../repo/spec.md\n\nBody.\n"
    files = {
        "docs/process/binding.md": binding,
        "spec.md": f"# S{CONJECTURE}\n{OPERATED}{whole}",
        TICKET: ticket,
    }
    root = repository(tmp_path / "repo", files)
    install_hooks(root)
    report = run(root, TICKET)
    assert report.ok, report.failures
    assert report.parent == "spec.md"
    assert git(root, "show", f"HEAD:{report.parent}").startswith("# S")


def test_the_tickets_own_line_wins_over_its_parents(tmp_path: Path) -> None:
    whole = FLAG + SIGNAL + LOAD + SECURITY
    assert operated(tmp_path / "said", whole, "- Flag: <flag>\n").ok
    bare = operated(tmp_path / "bare", "- Flag: `none`\n", whole)
    assert [failure.detail for failure in bare.failures] == [
        (
            f"{TICKET}: `## Operability` lacks `Flag:` (the flag the behaviour ships behind);"
            " write each, or `none` and why"
        )
    ]


def test_the_report_names_the_parent_as_a_path_git_reads(tmp_path: Path) -> None:
    report = operated(tmp_path / "local", FLAG + SIGNAL + LOAD + SECURITY, "")
    assert report.parent == ".scratch/f/spec.md"
    assert git(tmp_path / "local", "show", f"HEAD:{report.parent}").startswith("# F")
    assert json.loads(json.dumps(asdict(report)))["parent"] == ".scratch/f/spec.md"
    files = {
        ".scratch/f/spec.md": "# F\n\n## Solution\n\nX." + CONJECTURE,
        TICKET: "# 01: T\n\nStatus: ready-for-agent\n\nBody.\n",
    }
    assert run(repository(tmp_path / "beside", files), TICKET).parent == ".scratch/f/spec.md"
    child = issue(body="**Parent:** #12\n\n## What to build\n\nA slice.\n")
    forge = run(repository(tmp_path / "forge"), "4", ParentGh(child, spec("X." + CONJECTURE)))
    assert forge.parent == "#12"
    assert run(repository(tmp_path / "orphan"), "4", gh_returning(issue())).parent is None


def test_the_report_says_whether_the_project_is_deployed(tmp_path: Path) -> None:
    for name, extra, deployed in (
        ("live", events("irreplaceable-data, deployed"), True),
        ("young", events("none"), False),
        ("other", events("depended-on"), False),
        ("unlined", ("", ""), True),
    ):
        report = adopted(tmp_path / name, "library", BODY, extra=extra)
        assert report.deployed is deployed, name
        assert json.loads(json.dumps(asdict(report)))["deployed"] is deployed, name
    assert run(repository(tmp_path / "bare"), "4", gh_returning(issue())).deployed is False


YES = "- Flag: `notes`, off until the owner switches it on\n"
NO = (
    "- Flag: none: the owner chose to have it appear as soon as it is finished, while the"
    " project is not deployed\n"
)
HIDDEN = {"form": "hidden", "key": "notes"}
APPEARS = {"form": "appears", "key": None}
UNASKED = {"form": "unasked", "key": None}
LONG = "k" * 80


def flag_of(report: preflight.Report) -> object:
    return json.loads(json.dumps(asdict(report)))["flag"]


@pytest.mark.parametrize(
    ("line", "flag"),
    [
        (YES, HIDDEN),
        ("- **Flag:** **`notes`**, off until the owner switches it on.\n", HIDDEN),
        (NO, APPEARS),
        (NO.replace("none:", "`none`:"), APPEARS),
        ("- Flag: none: the command only reads\n", UNASKED),
        ("- Flag: `notes`, default off\n", UNASKED),
        ("- Flag: `notes`, off until the owner says so\n", UNASKED),
        (NO.replace("deployed\n", "deployed yet\n"), UNASKED),
        (YES + YES, HIDDEN),
        (f"```\n{NO}```\n{YES}", HIDDEN),
        (f"~~~~\n{NO}~~~~~\n{YES}", HIDDEN),
        (YES.replace("notes", LONG), {"form": "hidden", "key": LONG}),
    ],
)
def test_the_report_says_which_form_the_flag_line_takes(
    tmp_path: Path, line: str, flag: dict[str, object]
) -> None:
    for name, extra in (
        ("young", events("none")),
        ("live", events("deployed")),
        ("unlined", ("", "")),
    ):
        report = adopted(tmp_path / name, "cli", BODY + f"\n## Operability\n\n{line}", extra=extra)
        assert report.ok, report.failures
        assert flag_of(report) == flag, name


def test_the_flag_line_the_report_reads_is_the_tickets_else_its_parents(tmp_path: Path) -> None:
    rest = SIGNAL + LOAD + SECURITY
    assert flag_of(operated(tmp_path / "inherited", rest, YES)) == HIDDEN
    assert flag_of(operated(tmp_path / "own", NO + rest, YES)) == APPEARS
    library = adopted(tmp_path / "library", "library", BODY + f"\n## Operability\n\n{YES}")
    assert flag_of(library) == UNASKED, "a library is never asked"
    assert flag_of(run(repository(tmp_path / "bare"), "4", gh_returning(issue()))) == UNASKED
    refused = adopted(tmp_path / "silent", "cli", BODY)
    assert (checks(refused), flag_of(refused)) == (["operability"], UNASKED)
    fenced = adopted(tmp_path / "fenced", "cli", BODY + f"\n## Operability\n\n```\n{YES}```\n")
    assert (checks(fenced), flag_of(fenced)) == (["operability"], UNASKED)
    assert fenced.failures[0].detail.startswith("4: `## Operability` lacks `Flag:`")


@pytest.mark.parametrize(
    ("own", "inherited"),
    [
        (YES + NO, ""),
        (NO + YES, ""),
        (f"{NO}- Flag: none: the command only reads\n", ""),
        ("", YES + NO),
        (YES + YES.replace("notes", "lists"), ""),
    ],
)
def test_flag_lines_that_disagree_read_as_unasked_and_are_named(
    tmp_path: Path, own: str, inherited: str
) -> None:
    rest = SIGNAL + LOAD + SECURITY
    report = operated(tmp_path, own + rest, inherited)
    assert (checks(report), flag_of(report)) == (["operability"], UNASKED)
    said = report.failures[0].detail
    assert "has `Flag:` lines that disagree" in said, said
    for line in (own or inherited).splitlines():
        assert f'"{line.removeprefix("- Flag: ")}"' in said, said


def test_a_flag_key_longer_than_eighty_characters_is_refused(tmp_path: Path) -> None:
    line = "- Flag: `" + "k" * 81 + "`, off until the owner switches it on\n"
    report = adopted(tmp_path, "cli", BODY + f"\n## Operability\n\n{line}", extra=events("none"))
    assert (checks(report), flag_of(report)) == (["operability"], UNASKED)
    said = report.failures[0].detail
    assert said == (
        "4: `## Operability` has `Flag:` with a key of 81 characters, and a key is at most 80;"
        " write each, or `none` and why"
    )


@pytest.mark.parametrize(
    "value", ["deployed (since March)", "Deployed", "deployed.", "none: still young", "launched"]
)
def test_a_life_events_value_the_preflight_cannot_read_is_refused(
    tmp_path: Path, value: str
) -> None:
    report = adopted(tmp_path, "cli", BODY + f"\n## Operability\n\n{NO}", extra=events(value))
    assert checks(report) == ["life-events"]
    said = report.failures[0].detail
    assert said == (
        f"the binding's `- Life events:` line reads `{value}`, which the preflight cannot read:"
        " it takes `none`, or one or more of `deployed`, `irreplaceable-data`, `depended-on`"
        " joined by commas"
    )
    for name, fine in (("ticked", "`deployed`"), ("two", "deployed, depended-on")):
        body = BODY + f"\n## Operability\n\n{NO}"
        report = adopted(tmp_path / name, "cli", body, extra=events(fine))
        assert report.ok, (name, report.failures)


SPLIT_SPEC = (
    "# Notes\n\n## Solution\n\nX.\n\n## Operability\n\n"
    f"{YES}- Signal: a span per request\n- Load: the list route joins the load smoke\n"
    "- Security: one read route and no new input\n"
)


def split_part(tmp_path: Path, origin: str | None) -> preflight.Report:
    binding = "# Binding\n\n- Life events: none\n\n## Gates\n\n- Application types: service\n"
    root = repository(tmp_path, {"docs/process/binding.md": binding})
    install_hooks(root)
    ticket = f"{origin or ''}\n\n## What to build\n\nThe list.{CONJECTURE}\n"
    ticket += "## Acceptance criteria\n\n- [ ] a\n- [ ] b\n"
    whole = preflight.local_ticket("#13", f"# The list\n\n{ticket}")
    part = split.Part("The list, part 2", ("b",), "The list, part 2.", ())
    body = split.written(whole, part, waits=[], label="ready-for-agent", carry=False)
    bodies = {"12": SPLIT_SPEC, "13": ticket, "21": body} if origin else {"21": body}

    def gh(args: Sequence[str]) -> str | None:
        if args[2] not in bodies:
            return None
        return json.dumps(
            {
                "number": int(args[2]),
                "title": f"Issue {args[2]}",
                "body": bodies[args[2]],
                "labels": [{"name": "ready-for-agent"}],
                "state": "OPEN",
            }
        )

    return preflight.preflight("21", root, base="main", branch=None, gh=gh)


def test_a_part_that_names_no_parent_is_told_to_add_its_tickets_parent_line(
    tmp_path: Path,
) -> None:
    report = split_part(tmp_path / "linked", "Parent: #12")
    assert (report.ok, checks(report)) == (False, ["operability"])
    said = report.failures[0].detail
    assert said.startswith("21: the part names no parent, and the ticket it was split from, #13,")
    assert 'names #12; add its line "Parent: #12" to the part' in said
    assert "or run `/ratchet:conjecture 21`, which writes it" in said
    assert "lacks" not in said
    for name, line in (("bold", "**Parent:** `#12`"), ("noted", "Parent: #12 (the list spec)")):
        said = split_part(tmp_path / name, line).failures[0].detail
        assert f'names #12; add its line "{line}" to the part' in said, name
    for name, origin in (("unlinked", "Blocked by: none"), ("gone", None)):
        report = split_part(tmp_path / name, origin)
        assert checks(report) == ["operability"], name
        assert report.failures[0].detail.startswith("21: `## Operability` lacks `Flag:`"), name


def test_the_critic_runs_for_depended_on_or_high_consequence_projects(tmp_path: Path) -> None:
    gh = gh_returning(issue(body=BODY, labels=("ready-for-agent",)))
    asked = adopted(
        tmp_path / "asked", "library", BODY, extra=events("deployed, depended-on"), gh=gh
    )
    assert asked.critic
    assert "`depended-on`: others rely on it" in asked.critic_reason
    high_only = adopted(
        tmp_path / "high-only",
        "library",
        BODY,
        extra=("- Life events: none\n- Stakes: high-consequence\n", ""),
        gh=gh,
    )
    assert high_only.critic
    assert "`- Stakes: high-consequence`" in high_only.critic_reason
    high_both = adopted(
        tmp_path / "high-both",
        "library",
        BODY,
        extra=("- Life events: depended-on\n- Stakes: `high-consequence`\n", ""),
        gh=gh,
    )
    assert high_both.critic
    assert "`depended-on`: others rely on it" in high_both.critic_reason
    for name, extra in (
        ("none", events("none")),
        ("deployed", events("deployed")),
        ("standard", ("- Life events: none\n- Stakes: standard\n", "")),
    ):
        report = adopted(tmp_path / name, "library", BODY, extra=extra, gh=gh)
        assert not report.critic
        assert "declares no `depended-on` life event and standard stakes" in report.critic_reason
    assert adopted(tmp_path / "unlined", "library", BODY, extra=("", ""), gh=gh).critic
    bare = run(repository(tmp_path / "bare"), "4", gh)
    assert not bare.critic
    assert "declares no `depended-on` life event and standard stakes" in bare.critic_reason
    assert json.loads(json.dumps(asdict(asked)))["critic"] is True
    assert json.loads(json.dumps(asdict(high_only)))["critic"] is True


class Opened:
    paths: list[str] | None = None


@functools.cache
def watching() -> type[Opened]:
    def hook(event: str, args: tuple[object, ...]) -> None:
        if event == "open" and Opened.paths is not None and isinstance(args[0], str):
            Opened.paths.append(args[0])

    sys.addaudithook(hook)
    return Opened


UNSTEERED_BY_THE_TRACKER = (".ratchet", "quality/owed.toml")


def unsteered(relative: str) -> bool:
    return any(
        relative == part or relative.startswith(f"{part}/") for part in UNSTEERED_BY_THE_TRACKER
    )


def opened_by(root: Path, read: Callable[[], object]) -> set[str]:
    watch = watching()
    watch.paths = []
    try:
        read()
        seen = watch.paths
    finally:
        watch.paths = None
    inside = (
        posixpath.normpath(os.path.relpath(path, root))
        for path in seen
        if os.path.normpath(path).startswith(f"{root}{os.sep}")
    )
    return {relative for relative in inside if not unsteered(relative)}


TRACKER = {
    ".scratch/thing/spec.md": spec("## Problem\n\nA thing."),
    ".scratch/thing/issues/01-a.md": "# 01: A\n\nStatus: done\n",
    ".scratch/thing/issues/02-b.md": "# 02: B\n\nStatus: needs-triage\n",
    ".scratch/thing/issues/03-c.md": "# 03: C\n\nStatus: resolved\n",
    ".scratch/other/spec.md": spec("## Problem\n\nAnother."),
    ".scratch/other/issues/05-e.md": "# 05: E\n\nStatus: closed\n",
}
BUILT = ".scratch/thing/issues/04-d.md"


@pytest.mark.parametrize(
    ("lines", "whole", "status"),
    [
        (
            "Blocked by: 01, 03-c.md",
            {BUILT, ".scratch/thing/spec.md"},
            {".scratch/thing/issues/01-a.md", ".scratch/thing/issues/03-c.md"},
        ),
        (
            "Parent: ../../other/spec.md\n\nBlocked by: #5",
            {BUILT, ".scratch/other/spec.md"},
            {".scratch/other/issues/05-e.md"},
        ),
        (
            "Blocked by: 01-a.md, 02",
            {BUILT, ".scratch/thing/spec.md"},
            set(TRACKER)
            - {
                ".scratch/other/spec.md",
                ".scratch/other/issues/05-e.md",
                ".scratch/thing/spec.md",
                ".scratch/thing/issues/03-c.md",
            },
        ),
    ],
    ids=["the spec beside it and two blockers", "a parent line and a number", "an open blocker"],
)
def test_the_readers_of_a_ticket_read_only_what_reads_names(
    tmp_path: Path, *, lines: str, whole: set[str], status: set[str]
) -> None:
    ticket = f"# 04: D\n\nStatus: ready-for-agent\n\n{lines}\n"
    repository(tmp_path, {**TRACKER, BUILT: ticket})
    parsed = preflight.local_ticket(BUILT, ticket)
    named = preflight.reads(parsed, tmp_path)
    assert named == (frozenset(whole), frozenset(status))
    offline: Gh = gh_returning(None)
    seen = drain.Seen(base="main", merged=frozenset(), trees=frozenset(), queued=frozenset())
    entry = drain.Entry(BUILT, parsed.title, "feature/4-d", drain.BUILDABLE)
    readers: dict[str, Callable[[], object]] = {
        "preflight": lambda: preflight.preflight(
            BUILT, tmp_path, base="main", branch=None, gh=offline
        ),
        "drain": lambda: drain.pending(entry, parsed, drain=drain.Drain(tmp_path, None), seen=seen),
        "route": lambda: (
            route.unstated(parsed, tmp_path, offline),
            route.blocking([parsed], tmp_path, offline),
        ),
    }
    for name, read in readers.items():
        assert opened_by(tmp_path, read) <= whole | status, name
    assert opened_by(tmp_path, readers["preflight"]) == whole | status


def test_a_ticket_that_states_a_size_over_the_product_ceiling_is_refused_before_a_spec_run(
    tmp_path: Path,
) -> None:
    root = repository(
        tmp_path,
        {
            "docs/process/binding.md": "# Binding\n\n- Life events: none\n",
            "quality/thresholds.toml": (
                "[ceilings.change]\nproduct_files = 25\nproduct_lines = 1000\ntest_lines = 3000\n"
            ),
        },
    )
    install_hooks(root)

    def sized(text: str) -> preflight.Report:
        body = BODY + text
        return run(root, "4", gh_returning(issue(body=body, labels=("ready-for-agent",))))

    assert sized("\n## Size\n\n- Product lines: 1000\n- Product files: 25\n").ok
    assert sized("").ok, "no estimate stated: the spec stage estimates the whole change"
    report = sized("\n## Size\n\n- Product lines: ~1,200\n- Product files: 9\n")
    assert checks(report) == ["size"]
    assert "1200 product lines, ceiling 1000" in report.failures[0].detail
    assert "9 product files" not in report.failures[0].detail
    assert "orchestrator splits the ticket itself" in report.failures[0].produce
    assert checks(sized("\n## Size\n\n- Product files: 26\n")) == ["size"]

    write(
        root,
        "quality/thresholds.toml",
        (
            "[ceilings.change]\nproduct_files = 25\nproduct_files_hard = 60\n"
            "product_lines = 1000\nproduct_lines_hard = 2500\ntest_lines = 3000\n"
        ),
    )
    snapshot(root, "chore: add hard ceilings")
    assert sized("\n## Size\n\n- Product lines: 1800\n- Product files: 40\n").ok
    over_hard = sized("\n## Size\n\n- Product lines: 2600\n- Product files: 65\n")
    assert checks(over_hard) == ["size"]
    assert "2600 product lines, ceiling 2500" in over_hard.failures[0].detail
    assert "65 product files, ceiling 60" in over_hard.failures[0].detail


def test_an_owed_item_an_agent_writes_stops_a_feature_and_names_the_step(tmp_path: Path) -> None:
    files = {"docs/process/binding.md": "# Binding\n"}
    root = repository(tmp_path, files)
    install_hooks(root)
    ledger = [owed.Entry("docs/process/binding.md", "signs", "has no section", "0.12.0")]
    write(root, "quality/owed.toml", owed.render(ledger))
    snapshot(root, "chore: the upgrade")
    report = run(root, "4", gh_returning(issue(labels=("ready-for-agent",))))
    assert checks(report) == ["fill"]
    assert report.failures[0].produce == "/ratchet:fill"
    write(root, "quality/owed.toml", owed.render([owed.Entry("a", "architecture", "x", "0.12.0")]))
    snapshot(root, "chore: only the architecture is owed")
    assert checks(run(root, "4", gh_returning(issue(labels=("ready-for-agent",))))) == []


GATE_ROWS = (
    "| Question | Tool | Tier | Threshold source | Entry point |\n"
    "| --- | --- | --- | --- | --- |\n"
    "| format | fmt | 0 | | `just fmt-check` |\n"
    "| the whole suite | runner | 1 | | `just tests` |\n"
    "| the browser suite | driver | 2 | | `just e2e-browser` |\n"
)
NAMING_BINDING = f"# Binding\n\n## Gates\n\n{GATE_ROWS}"


def criteria_body(*items: str) -> str:
    lines = "".join(f"- [ ] {item}\n" for item in items)
    return f"## What to build\n\nA thing.\n\n## Acceptance criteria\n\n{lines}" + CONJECTURE


def gates_named(*items: str) -> list[tuple[str, str, str]]:
    found = preflight.named_gates(criteria_body(*items), NAMING_BINDING)
    return [(named.gate, named.tier, named.criterion) for named in found]


def test_a_criterion_names_a_gate_by_its_name_as_a_code_span() -> None:
    assert gates_named("`e2e-browser` is green") == [("e2e-browser", "2", "`e2e-browser` is green")]


def test_a_criterion_names_a_gate_by_its_entry_point_as_a_code_span() -> None:
    assert gates_named("`just e2e-browser` passes") == [
        ("e2e-browser", "2", "`just e2e-browser` passes")
    ]


def test_a_gate_named_in_prose_without_a_code_span_is_not_named() -> None:
    assert gates_named("the e2e-browser gate is green", "just e2e-browser passes") == []


def test_a_code_span_that_is_not_a_gate_of_the_binding_is_not_named() -> None:
    assert gates_named("`render` returns `None`", "`e2e-mobile` is green") == []


def test_each_criterion_that_names_a_gate_is_returned_with_the_tier_of_its_gate() -> None:
    assert gates_named(
        "`tests` and `e2e-browser` are green",
        "the list renders",
        "`fmt-check` is green again",
    ) == [
        ("tests", "1", "`tests` and `e2e-browser` are green"),
        ("e2e-browser", "2", "`tests` and `e2e-browser` are green"),
        ("fmt-check", "0", "`fmt-check` is green again"),
    ]


def test_a_continuation_line_belongs_to_its_criterion() -> None:
    body = criteria_body("The page is saved\n  and `e2e-browser` is green")
    named = preflight.named_gates(body, NAMING_BINDING)
    assert [n.gate for n in named] == ["e2e-browser"]


def test_only_the_acceptance_criteria_name_gates() -> None:
    body = "## What to build\n\n`e2e-browser` is green.\n\n## Acceptance criteria\n\n- [ ] one\n"
    assert preflight.named_gates(body, NAMING_BINDING) == []


def test_before_adoption_no_gate_can_be_named() -> None:
    assert preflight.named_gates(criteria_body("`e2e-browser` is green"), None) == []


def test_the_report_carries_the_named_gates_as_json(tmp_path: Path) -> None:
    root = repository(tmp_path, {"docs/process/binding.md": NAMING_BINDING})
    install_hooks(root)
    body = criteria_body("`e2e-browser` is green")
    report = run(root, "4", gh_returning(issue(body=body, labels=("ready-for-agent",))))
    assert asdict(report)["named_gates"] == [
        {"gate": "e2e-browser", "tier": "2", "criterion": "`e2e-browser` is green"}
    ]
