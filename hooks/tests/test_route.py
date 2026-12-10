import json
from collections.abc import Sequence
from pathlib import Path

import pytest

import documents
import drain
import hooks_installed
import merge
import merge_ready
import owed
import queue_notes
import route
import triggers
from tests.repos import branch, commit, git, install_hooks, repository, write
from tests.test_merge import FEATURE, binding
from tests.test_merge_ready import BASE, VERDICT

Out = pytest.CaptureFixture[str]
REAL_CHECK = hooks_installed.check
STANZA = "# P\n\nLoad the `ratchet:method` skill first.\n"
CONJECTURE = (
    "\n\n## Conjecture\n\nOne script decides the route; the refuter is a wrong command on a"
    " known state. Alternatives: the model guesses (killed: it drifts).\n"
)
PIN = f"- Ratchet plugin: 999.0.0 at {'0' * 40}\n"
BINDING = (
    f"# Binding\n\n{PIN}\n- Default branch: `main`\n\n| Entry point | Command |\n| --- | --- |\n"
    "| check | `just check` |\n"
    "| merge | `just merge` |\n"
)
ADOPTED = {
    "AGENTS.md": STANZA,
    "docs/agents/issue-tracker.md": "GitHub\n",
    "docs/process/binding.md": BINDING,
    "GLOSSARY.md": "# Glossary\n\n**Customer**: who pays.\n",
    "docs/design-brief.md": "# Brief\n",
}


@pytest.fixture(autouse=True)
def hooks_are_installed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(hooks_installed, "check", lambda _root: None)


class FakeGh:
    def __init__(self, **answers: str | None) -> None:
        self.answers = answers
        self.calls: list[Sequence[str]] = []

    def __call__(self, args: Sequence[str]) -> str | None:
        self.calls.append(args)
        if args[0] == "pr":
            return self.answers.get("pr")
        if args[1] == "view":
            return self.answers.get(f"issue_{args[2]}")
        return self.answers.get("issues")


def issues(*items: tuple[int, str, str]) -> str:
    return json.dumps([{"number": n, "title": t, "body": b} for n, t, b in items])


def expire(root: Path) -> None:
    assert documents.main(["documents.py", "expire", "--root", str(root)]) == 0
    commit(root, "docs: expire")


def test_the_stages_before_adoption(tmp_path: Path) -> None:
    assert route.decide(tmp_path / "loose", None).command == route.INIT
    root = repository(tmp_path, {"README.md": "# A\n"})
    assert route.decide(root, None) == route.Step(
        route.INIT, "AGENTS.md does not name the method", route.TRACKER_SETUP, "init"
    )
    write(root, "CLAUDE.md", STANZA)
    commit(root, "chore: stanza")
    assert route.decide(root, None).command == route.TRACKER_SETUP
    write(root, "docs/agents/issue-tracker.md", "GitHub\n")
    commit(root, "chore: tracker")
    assert route.decide(root, None).command == route.ADOPT
    assert route.decide(root, None).then == route.GRILL


def test_a_dirty_tree_is_finished_first_and_never_committed_on_the_default_branch(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path, ADOPTED)
    write(root, "src/x.py", "x = 1\n")
    step = route.decide(root, None)
    assert step.command == "run `just check`, then commit on a branch of its own, never on `main`"
    assert step.stage == "change"
    assert step.then.startswith("`just merge <branch>` merges it when")
    branch(root, "feature/4-x")
    assert (
        route.decide(root, None).command == "run `just check`, then commit on branch `feature/4-x`"
    )
    write(root, "docs/process/binding.md", "# Binding without a table\n")
    assert route.check_command(root) == route.CHECK_FALLBACK


MANIFEST = (
    '[[group]]\nname = "records"\nreason = "Added to, never changed."\nedit = "append"\n'
    'paths = ["docs/adr/**", "GLOSSARY.md"]\n\n'
    '[[group]]\nname = "decisions"\nreason = "The owner\'s."\npaths = ["docs/process/**"]\n'
)


@pytest.mark.parametrize(
    ("files", "listed"),
    [
        ({".scratch/f/spec.md": "# F\n"}, ".scratch/f/spec.md"),
        (
            {f".scratch/f/issues/0{n}-x.md": "# X\n" for n in range(1, 6)},
            (
                ".scratch/f/issues/01-x.md, .scratch/f/issues/02-x.md, .scratch/f/issues/03-x.md"
                " and 2 more"
            ),
        ),
    ],
)
def test_records_alone_on_the_default_branch_are_an_agents_to_land(
    tmp_path: Path, files: dict[str, str], listed: str
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    for path, text in files.items():
        write(root, path, text)
    step = route.decide(root, None)
    assert step.command == "`just merge --records`"
    assert step.stage == "records"
    assert step.then == route.NEXT
    assert f"holds records alone ({listed}): an agent runs this" in step.why
    git(root, "remote", "add", "origin", "https://example.invalid/r.git")
    step = route.decide(root, None)
    assert step.command == f"commit them on a branch of their own, then {route.PULL_REQUEST}"
    assert step.then == route.WAIT


@pytest.mark.parametrize(
    ("manifest", "files"),
    [
        (MANIFEST, {".scratch/f/spec.md": "# F\n", "src/x.py": "x = 1\n"}),
        (MANIFEST, {"docs/process/notes.md": "# Notes\n"}),
        (None, {".scratch/f/spec.md": "# F\n"}),
    ],
    ids=["code among records", "a guard path", "no manifest on the default branch"],
)
def test_more_than_records_on_the_default_branch_goes_on_a_branch(
    tmp_path: Path, manifest: str | None, files: dict[str, str]
) -> None:
    root = repository(tmp_path, ADOPTED | ({"guards/manifest.toml": manifest} if manifest else {}))
    for path, text in files.items():
        write(root, path, text)
    assert route.decide(root, None).stage == "change"


def test_records_on_a_detached_head_go_on_a_branch(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    git(root, "checkout", "-q", "--detach")
    write(root, ".scratch/f/spec.md", "# F\n")
    assert route.decide(root, None).stage == "change"


def test_a_records_branch_the_judge_left_to_the_owner_is_named(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    branch(root, "records/20261113-031415")
    write(root, ".scratch/f/issues/01-x.md", "Status: ready-for-agent\n")
    commit(root, "docs(records): land what the owner's conversation wrote")
    git(root, "checkout", "-q", "main")
    step = route.decide(root, None)
    assert step.command == (
        "`git switch main && git merge --no-ff records/20261113-031415`, typed by the owner"
    )
    assert step.why == (
        "the merge judge leaves branch `records/20261113-031415` to the owner, and its change holds"
        " only records, so the owner merges or deletes it: no verdict record"
        " (docs/features/<slug>/verdict.json) is part of the change, so it is not the product of"
        " the pipeline; its paths are records, but .scratch/f/issues/01-x.md gives a ticket the"
        " agent-ready label `ready-for-agent`, which is the owner's act;"
        " `just merge records/20261113-031415` prints every reason"
    )
    assert step.stage == "records"


def test_a_records_branch_a_stopped_run_committed_is_an_agents_to_merge(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    branch(root, "records/20261113-064145")
    write(root, ".scratch/f/spec.md", "# F\n")
    commit(root, "docs(records): land what the owner's conversation wrote")
    git(root, "checkout", "-q", "main")
    step = route.decide(root, None)
    assert step == route.Step(
        "`just merge records/20261113-064145`",
        "branch `records/20261113-064145` holds records and was not merged; its change holds only"
        " records, and the merge judge passes them, so an agent runs this, and it merges them when"
        " `check` is green on the merge result",
        route.NEXT,
        "records",
    )


def tickets_on(root: Path, name: str, when: str = "2026-01-01T00:00:00") -> None:
    branch(root, name)
    write(root, ".scratch/f/issues/01-x.md", "Status: ready-for-agent\n")
    git(root, "add", "--all")
    git(root, "commit", "-q", "-m", "docs: tickets", "--date", when)
    git(root, "checkout", "-q", "main")


def test_a_tickets_branch_under_any_name_the_judge_left_to_the_owner_is_named(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    tickets_on(root, "tickets/add-see-tick-off")
    step = route.decide(root, None)
    assert step.command == (
        "`git switch main && git merge --no-ff tickets/add-see-tick-off`, typed by the owner"
    )
    assert step.stage == "records"
    assert "branch `tickets/add-see-tick-off`" in step.why
    assert "its change holds only records, so the owner merges or deletes it" in step.why
    assert "such branches wait" not in step.why


@pytest.mark.parametrize(
    ("name", "path", "noted"),
    [
        ("feature/4-x", ".scratch/f/spec.md", False),
        ("queue/x", ".scratch/f/spec.md", True),
        ("feature/4-x", "docs/features/x/verdict.json", False),
    ],
    ids=["feature branch with a spec", "branch with a drain note", "feature branch with a verdict"],
)
def test_a_branch_a_run_owns_is_not_waiting_records(
    tmp_path: Path, name: str, path: str, *, noted: bool
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    branch(root, name)
    write(root, path, "{}\n" if path.endswith(".json") else "# F\n")
    commit(root, "docs: spec")
    git(root, "checkout", "-q", "main")
    if noted:
        queue_notes.write_note(queue_notes.note_path(root, name), {"outcome": "waits"})
    assert route.records_waiting(route.observe(root)) is None


def test_a_branch_that_changes_nothing_is_not_waiting_records(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    branch(root, "empty/work")
    commit(root, "chore: nothing yet")
    git(root, "checkout", "-q", "main")
    assert route.records_waiting(route.observe(root)) is None


def test_a_branch_checked_out_in_a_linked_work_tree_waits_until_it_is_removed(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path / "main", {**ADOPTED, "guards/manifest.toml": MANIFEST})
    tickets_on(root, "tickets/a")
    other = tmp_path / "other"
    git(root, "worktree", "add", "-q", str(other), "tickets/a")
    assert route.records_waiting(route.observe(root)) is None
    git(root, "worktree", "remove", str(other))
    step = route.records_waiting(route.observe(root))
    assert step is not None
    assert "tickets/a" in step.why


def test_the_checked_out_branch_is_not_waiting_records(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    tickets_on(root, "tickets/a")
    git(root, "checkout", "-q", "tickets/a")
    checkout = route.observe(root)
    assert checkout is not None
    assert route.records_waiting(checkout) is None
    assert route.decide(root, None).stage != "records"


def test_the_oldest_of_two_waiting_branches_is_named_with_the_count(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    tickets_on(root, "tickets/newer", "2026-03-01T00:00:00")
    tickets_on(root, "tickets/older", "2026-02-01T00:00:00")
    step = route.decide(root, None)
    assert step.command.startswith("`git switch main && git merge --no-ff tickets/older`")
    assert step.why.endswith("; 2 such branches wait, and this is the oldest")


@pytest.mark.parametrize(
    "committed", [False, True], ids=["in the commit hooks", "after its commit"]
)
def test_a_run_stopped_on_its_records_branch_is_resumed_by_the_same_command(
    tmp_path: Path, *, committed: bool
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    branch(root, "records/20261113-064102")
    write(root, ".scratch/f/spec.md", "# F\n")
    git(root, "add", "--all")
    if committed:
        commit(root, "docs(records): land what the owner's conversation wrote")
    step = route.decide(root, None)
    assert step == route.Step(
        "`just merge --records`",
        "a run of `just merge --records` stopped on branch `records/20261113-064102` before it"
        " switched back to `main`: an agent runs it again, and it picks up where that run stopped",
        route.NEXT,
        "records",
    )


def test_a_working_branch_waits_for_its_pull_request(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    git(root, "remote", "add", "origin", "https://example.invalid/r.git")
    branch(root, "feature/4-x")
    offline = route.decide(root, None)
    assert offline.command == route.PULL_REQUEST
    assert "forge was not checked offline" in offline.why
    assert "has no open pull request" not in offline.why
    failed = route.decide(root, FakeGh(pr=None))
    assert failed.stage == "pull-request"
    assert "forge could not be read" in failed.why
    assert "has no open pull request" not in failed.why
    assert "forge could not be read" in route.decide(root, FakeGh(pr="not json")).why
    assert "forge could not be read" in route.decide(root, FakeGh(pr="123")).why
    confirmed_empty = route.decide(root, FakeGh(pr="[]"))
    assert confirmed_empty.stage == "pull-request"
    assert confirmed_empty.why == "branch `feature/4-x` is clean and has no open pull request"
    confirmed_merged = route.decide(root, FakeGh(pr='{"state": "MERGED"}'))
    assert confirmed_merged.stage == "pull-request"
    assert confirmed_merged.why == "branch `feature/4-x` is clean and has no open pull request"
    waiting = route.decide(root, FakeGh(pr='{"state": "OPEN", "url": "https://x/pull/1"}'))
    assert waiting.command == route.WAIT
    assert "https://x/pull/1" in waiting.why
    listed = route.decide(
        root, FakeGh(pr='[{"state": "CLOSED"}, {"state": "OPEN", "url": "https://x/pull/2"}]')
    )
    assert listed.command == route.WAIT
    assert "https://x/pull/2" in listed.why
    write(root, "src/x.py", "x = 1\n")
    assert route.decide(root, None).then == route.PULL_REQUEST


def test_empty_ticket_step_distinguishes_offline_and_failed_tracker_from_empty(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path, ADOPTED)
    assert route.decide(root, None).why == "no open ticket carries the agent-ready label"
    git(root, "remote", "add", "origin", "https://example.invalid/r.git")
    assert "tracker was not checked offline" in route.decide(root, None).why
    assert "tracker could not be read" in route.decide(root, FakeGh(issues=None)).why
    assert route.decide(root, FakeGh(issues="[]")).why == (
        "no open ticket carries the agent-ready label"
    )


def test_online_route_main_runs_gh_in_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: Out
) -> None:
    root = repository(tmp_path, ADOPTED)
    git(root, "remote", "add", "origin", "https://example.invalid/r.git")
    branch(root, "feature/4-x")
    seen: list[tuple[Sequence[str], Path | None]] = []

    def fake_gh(args: Sequence[str], *, cwd: Path | None = None) -> str | None:
        seen.append((args, cwd))
        return '[{"state": "OPEN", "url": "https://x/pull/80"}]'

    monkeypatch.setattr(route.preflight, "run_gh", fake_gh)
    assert route.main(["route", "--root", str(root)]) == 0
    assert seen == [
        (
            ["pr", "list", "--head", "feature/4-x", "--state", "open", "--json", "state,url"],
            root.resolve(),
        )
    ]
    assert "https://x/pull/80" in capsys.readouterr().out


def test_the_records_come_before_any_ticket(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "GLOSSARY.md": "# <project>\n"})
    assert route.decide(root, None) == route.Step(
        route.GRILL,
        "GLOSSARY.md still holds the `<project>` placeholder",
        f"{route.SPEC}, then {route.TICKETS}",
        "records",
    )
    (root / "GLOSSARY.md").unlink()
    commit(root, "chore: drop")
    assert route.decide(root, None).why == "GLOSSARY.md is missing"
    write(root, "GLOSSARY.md", "# G\n")
    (root / "docs/design-brief.md").unlink()
    commit(root, "chore: brief")
    assert route.decide(root, None).why == "docs/design-brief.md is missing"


def test_tickets_on_the_tracker_route_to_conjecture_then_feature(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    assert route.decide(root, FakeGh(issues="[]")).command == route.SPEC
    gh = FakeGh(issues=issues((5, "Five", "Body."), (3, "Three", "Body.")))
    step = route.decide(root, gh)
    assert step.command == f"{route.CONJECTURE} 3"
    assert '"Three"' in step.why
    assert step.then == f"{route.FEATURE} 3"
    assert gh.calls[0][:4] == ["issue", "list", "--state", "open"]
    assert "ready-for-agent" in gh.calls[0]
    assert "--limit" in gh.calls[0]
    assert gh.calls[0][gh.calls[0].index("--limit") + 1] == str(route.ISSUE_LIST_LIMIT)
    built = route.decide(
        root, FakeGh(issues=issues((3, "Three", "Body."), (5, "Five", "X." + CONJECTURE)))
    )
    assert built.command == f"{route.FEATURE} 5"
    assert "or ask this session to build ticket 5 with you here" in built.why
    assert "poteto" not in built.why
    inherited = FakeGh(
        issues=issues((7, "Seven", "**Parent:** #12\n\nBody.")),
        issue_12=json.dumps(
            {
                "number": 12,
                "title": "Spec",
                "body": "S." + CONJECTURE,
                "labels": [],
                "state": "OPEN",
            }
        ),
    )
    assert route.decide(root, inherited).command == f"{route.FEATURE} 7"


def test_a_ticket_that_does_not_say_how_it_is_operated_routes_to_conjecture(
    tmp_path: Path,
) -> None:
    typed = BINDING + "\n- Life events: deployed\n\n## Gates\n\n- Application types: cli\n"
    root = repository(tmp_path, ADOPTED | {"docs/process/binding.md": typed})
    step = route.decide(root, FakeGh(issues=issues((5, "Five", "X." + CONJECTURE))))
    assert step.command == f"{route.CONJECTURE} 5"
    assert step.why == 'ticket 5 "Five" is agent-ready but does not say how it is operated'
    said = "X." + CONJECTURE + "\n## Operability\n\n- Flag: none: the command only reads\n"
    assert route.decide(root, FakeGh(issues=issues((5, "Five", said)))).command == (
        f"{route.FEATURE} 5"
    )


def test_tracker_answers_are_read_defensively(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    assert route.tracker_tickets(root, FakeGh(issues=None)) is None
    assert route.tracker_tickets(root, FakeGh(issues="nope")) is None
    assert route.tracker_tickets(root, FakeGh(issues='{"a": 1}')) == []
    assert route.tracker_tickets(root, FakeGh(issues='[1, {"number": "x"}]')) == []


def test_local_tickets_when_there_is_no_tracker(tmp_path: Path) -> None:
    files = {
        **ADOPTED,
        ".scratch/f/issues/01-a.md": "# 01: A\n\nStatus: ready-for-agent\n\nBody.\n",
        ".scratch/f/issues/02-b.md": "# 02: B\n\nStatus: needs-info\n",
        ".scratch/f/issues/03-c.md": "# 03: C\n\nStatus: ready-for-agent" + CONJECTURE,
    }
    root = repository(tmp_path, files)
    offline = route.decide(root, None)
    assert offline.command == f"{route.FEATURE} .scratch/f/issues/03-c.md"
    assert [t.ref for t in route.local_tickets(root)] == [
        ".scratch/f/issues/01-a.md",
        ".scratch/f/issues/03-c.md",
    ]
    assert route.decide(root, FakeGh(issues=None)).command == offline.command


def test_main_prints_the_three_lines_or_json(tmp_path: Path, capsys: Out) -> None:
    root = repository(tmp_path, {"README.md": "# A\n"})
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    out = capsys.readouterr().out.splitlines()
    assert out == [
        f"next: {route.INIT}",
        "why: AGENTS.md does not name the method",
        f"then: {route.TRACKER_SETUP}",
    ]
    assert route.main(["route", "--root", str(root), "--offline", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["stage"] == "init"


def test_without_a_forge_the_owner_merges_the_branch(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    write(root, "notes.md", "x\n")
    assert route.decide(root, None).then.startswith("`just merge <branch>` merges it when")
    branch(root, "feature/4-x")
    write(root, "src/x.py", "x = 1\n")
    assert route.decide(root, None).then.startswith("`just merge <branch>` merges it when")
    commit(root, "feat(x): x")
    step = route.decide(root, FakeGh(pr=None))
    assert step.stage == "merge"
    assert step.command == "`just merge feature/4-x`"
    write(root, "docs/process/binding.md", BINDING.replace("| merge | `just merge` |\n", ""))
    commit(root, "docs(process): a binding from before the merge entry point")
    assert (
        route.decide(root, None).command == "the binding's `merge` entry point with `feature/4-x`"
    )
    assert "then: `git switch main && git merge --no-ff feature/4-x`" in step.why
    assert ".scratch/changes/feature-4-x.md" in step.why


def test_a_ticket_waiting_on_an_open_blocker_is_not_built(tmp_path: Path) -> None:
    files = {
        **ADOPTED,
        ".scratch/f/issues/01-a.md": "# 01: A\n\nStatus: ready-for-human\n",
        ".scratch/f/issues/02-b.md": "# 02: B\n\nBlocked by: 01\n\nStatus: ready-for-agent"
        + CONJECTURE,
        ".scratch/f/issues/03-c.md": "# 03: C\n\nStatus: ready-for-agent\n\nBody.\n",
    }
    root = repository(tmp_path, files)
    assert route.decide(root, None).command == f"{route.CONJECTURE} .scratch/f/issues/03-c.md"
    (root / ".scratch/f/issues/03-c.md").unlink()
    commit(root, "docs(tracker): drop 03")
    held = route.decide(root, None)
    assert held.stage == "blocked"
    assert held.command == 'finish ticket .scratch/f/issues/01-a.md "A", then mark it resolved'
    write(
        root, ".scratch/f/issues/02-b.md", "# 02: B\n\nBlocked by: 09\n\nStatus: ready-for-agent\n"
    )
    commit(root, "docs(tracker): lost blocker")
    assert route.decide(root, None).command == route.SPEC


def test_a_ticket_whose_feature_run_blocked_waits_for_its_answer(
    tmp_path: Path,
) -> None:
    ticket = ".scratch/f/issues/02-b.md"
    files = {**ADOPTED, ticket: "# 02: B\n\nStatus: ready-for-agent" + CONJECTURE}
    root = repository(tmp_path, files)
    assert route.decide(root, None).command == f"{route.FEATURE} {ticket}"
    git(root, "switch", "-q", "-c", "feature/2-b")
    write(root, "docs/features/b/spec.md", "draft\n")
    git(root, "stash", "push", "-q", "-u", "-m", "feature/2-b: blocked run")
    git(root, "switch", "-q", "main")
    held = route.decide(root, None)
    assert held.stage == "blocked-run"
    assert "stash `feature/2-b: blocked run`" in held.command
    assert held.then.startswith(f"{route.FEATURE} {ticket}")
    write(root, "package.json", "{}\n")
    commit(root, "build: a move that answers nothing")
    assert route.decide(root, None).stage == "blocked-run"
    write(root, ticket, files[ticket] + "\n## Answers\n\nQ: a? A: b.\n")
    commit(root, "docs(tracker): answer the run")
    assert route.decide(root, None).command == f"{route.FEATURE} {ticket}", "the ticket changed"


HELD = ".scratch/f/issues/02-b.md"
HELD_TEXT = "# 02: B\n\nStatus: ready-for-agent" + CONJECTURE


@pytest.mark.parametrize(
    ("path", "text", "released"),
    [
        (".scratch/g/spec.md", "# G\n", False),
        (".scratch/g/issues/01-a.md", "# 01: A\n\nStatus: needs-triage\n", False),
        ("GLOSSARY.md", ADOPTED["GLOSSARY.md"] + "\n**Order**: what a customer places.\n", False),
        (HELD, HELD_TEXT + "\n## Answers\n\nQ: a? A: b.\n", True),
        (".scratch/f/spec.md", "# F\n\nThe owner's answer.\n", False),
        ("docs/adr/0002-x.md", "# X\n", False),
    ],
    ids=["a spec", "a ticket", "a term", "the answers", "another spec", "a decision"],
)
def test_records_an_agent_lands_do_not_release_a_blocked_run(
    tmp_path: Path, path: str, text: str, *, released: bool
) -> None:
    files = {**ADOPTED, "guards/manifest.toml": MANIFEST, HELD: HELD_TEXT}
    root = repository(tmp_path, files)
    git(root, "switch", "-q", "-c", "feature/2-b")
    write(root, "docs/features/b/spec.md", "draft\n")
    git(root, "stash", "push", "-q", "-u", "-m", "feature/2-b: blocked run")
    git(root, "switch", "-q", "main")
    write(root, path, text)
    commit(root, "docs(records): land what the owner's conversation wrote")
    step = route.decide(root, None)
    assert (step.stage, step.command) == (
        ("build", f"{route.FEATURE} {HELD}") if released else ("blocked-run", step.command)
    )


def blocked(root: Path, branch_name: str = "feature/2-b") -> None:
    git(root, "switch", "-q", "-c", branch_name)
    write(root, "docs/features/b/spec.md", "draft\n")
    git(root, "stash", "push", "-q", "-u", "-m", f"{branch_name}: blocked run")
    git(root, "switch", "-q", "main")


def test_agreeing_another_ticket_does_not_release_a_blocked_run(tmp_path: Path) -> None:
    first, other = ".scratch/f/issues/01-a.md", ".scratch/f/issues/02-b.md"
    files = {
        **ADOPTED,
        "guards/manifest.toml": MANIFEST,
        first: "# 01: A\n\nStatus: ready-for-agent" + CONJECTURE,
        other: "# 02: B\n\nBlocked by: 01\n\nStatus: needs-triage\n",
    }
    root = repository(tmp_path, files)
    blocked(root, "feature/1-a")
    assert route.decide(root, None).stage == "blocked-run"
    write(root, other, "# 02: B\n\nBlocked by: 01\n\nStatus: ready-for-agent" + CONJECTURE)
    commit(root, "docs(tracker): agree ticket 02")
    assert route.decide(root, None).stage == "blocked-run"


def test_an_unrelated_binding_edit_does_not_release_a_blocked_run(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST, HELD: HELD_TEXT})
    blocked(root)
    binding = (root / "docs/process/binding.md").read_text(encoding="utf-8")
    write(root, "docs/process/binding.md", binding + "\n- Note: an unrelated line\n")
    commit(root, "docs(process): an unrelated binding edit")
    assert route.decide(root, None).stage == "blocked-run"


def test_the_spec_a_ticket_inherits_releases_its_blocked_run(tmp_path: Path) -> None:
    text = "# 02: B\n\nParent: spec.md\n\nStatus: ready-for-agent" + CONJECTURE
    spec = ".scratch/f/issues/spec.md"
    files = {**ADOPTED, "guards/manifest.toml": MANIFEST, HELD: text, spec: "# F\n"}
    root = repository(tmp_path, files)
    blocked(root)
    assert route.decide(root, None).stage == "blocked-run"
    write(root, spec, "# F\n\nThe owner's answer.\n")
    commit(root, "docs(spec): answer the run")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"


def test_a_path_the_drain_recorded_as_the_cause_releases_a_blocked_run(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST, HELD: HELD_TEXT})
    blocked(root)
    result = {"guardEdits": [{"path": "package.json", "edit": "a dependency"}]}
    queue_notes.write_note(
        queue_notes.note_path(root, "feature/2-b"),
        {"causes": queue_notes.causes_of(result), "base": queue_notes.tip(root)},
    )
    write(root, "unrelated.txt", "x\n")
    commit(root, "build: something else")
    assert route.decide(root, None).stage == "blocked-run"
    write(root, "package.json", "{}\n")
    commit(root, "build: the guard edit the run named")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"


def test_a_run_that_named_no_path_is_released_only_by_dropping_its_stash(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, HELD: HELD_TEXT})
    blocked(root)
    write(root, "package.json", "{}\n")
    commit(root, "build: a move")
    assert not route.answered(root, "main", "stash@{0}", asked=[])


FORGE_TEXT = "X." + CONJECTURE


@pytest.mark.parametrize(("answered", "stage"), [(False, "blocked-run"), (True, "build")])
def test_a_forge_ticket_is_released_by_the_text_the_drain_compares(
    tmp_path: Path, *, answered: bool, stage: str
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST})
    ticket = route.tracker_tickets(root, FakeGh(issues=issues((5, "Five", FORGE_TEXT))))
    assert ticket
    blocked(root, route.own_branch(ticket[0]))
    queue_notes.write_note(
        queue_notes.note_path(root, route.own_branch(ticket[0])),
        {"digest": queue_notes.digest(ticket[0]), "base": queue_notes.tip(root)},
    )
    text = FORGE_TEXT + ("\n## Answers\n\nQ: a? A: b.\n" if answered else "")
    assert route.decide(root, FakeGh(issues=issues((5, "Five", text)))).stage == stage


@pytest.mark.parametrize("base", [None, "before"])
def test_a_note_older_than_the_blocked_run_does_not_release_it(
    tmp_path: Path, base: str | None
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST, HELD: HELD_TEXT})
    ticket = route.preflight.local_ticket(HELD, HELD_TEXT)
    note: dict[str, object] = {
        "digest": queue_notes.digest(ticket),
        "hold": True,
        "outcome": "parked",
    }
    if base is not None:
        note["base"] = queue_notes.tip(root)
    queue_notes.write_note(queue_notes.note_path(root, "feature/2-b"), note)
    write(root, HELD, HELD_TEXT + "\nNarrowed: the first half only\n")
    commit(root, "docs(tracker): narrow the ticket")
    blocked(root)
    step = route.decide(root, None)
    assert step.stage == "blocked-run"
    assert "feature/2-b: blocked run" in step.command


def test_only_a_blocked_run_holds_a_ticket(tmp_path: Path) -> None:
    files = {**ADOPTED, ".scratch/f/issues/02-b.md": "# 02: B\n\nStatus: ready-for-agent\n"}
    root = repository(tmp_path, files)
    git(root, "switch", "-q", "-c", "feature/2-b")
    write(root, "x.txt", "draft\n")
    git(root, "stash", "push", "-q", "-u", "-m", "feature/2-b: changes-requested run")
    git(root, "switch", "-q", "main")
    assert route.blocked_runs(root, "main") == {}
    assert route.decide(root, None).stage == "conjecture"


def test_an_unnumbered_ticket_is_held_by_its_slug() -> None:
    ticket = route.preflight.Ticket("idea.md", None, "Idea", "", (), is_open=True)
    assert route.stalled(ticket, {"feature/idea": "feature/idea: blocked run"}) == (
        "feature/idea: blocked run"
    )
    assert route.stalled(ticket, {"feature/other": "feature/other: blocked run"}) is None


def test_a_ticket_whose_branch_is_merged_is_resolved_not_rebuilt(tmp_path: Path) -> None:
    ticket = ".scratch/f/issues/02-b.md"
    files = {**ADOPTED, ticket: "# 02: B\n\nStatus: ready-for-agent" + CONJECTURE}
    root = repository(tmp_path, files)
    git(root, "branch", "feature/2-b-never-built")
    assert route.decide(root, None).stage == "build", "an empty branch is no merge"
    git(root, "switch", "-q", "-c", "feature/2-b")
    write(root, "src/b.py", "b = 1\n")
    commit(root, "feat(b): b")
    git(root, "switch", "-q", "main")
    git(root, "merge", "-q", "--no-ff", "feature/2-b", "-m", "Merge branch 'feature/2-b'")
    done = route.decide(root, None)
    assert done.stage == "resolve"
    assert done.command.startswith(f"mark ticket {ticket} resolved")
    assert "`feature/2-b`" in done.why
    write(root, ticket, "# 02: B\n\nStatus: resolved" + CONJECTURE)
    commit(root, "docs(tracker): resolve 02")
    assert route.decide(root, None).stage == "expire"
    expire(root)
    assert route.decide(root, None).stage == "specify"


def test_an_unnumbered_ticket_is_matched_by_its_branch() -> None:
    ticket = route.preflight.Ticket("idea.md", None, "Idea", "", (), is_open=True)
    assert route.finished(Path(), [ticket], ["feature/idea"]) is not None
    assert route.finished(Path(), [ticket], ["feature/other"]) is None


def test_open_local_tickets_none_agent_ready_are_triaged_before_a_new_spec(
    tmp_path: Path,
) -> None:
    files = {
        **ADOPTED,
        ".scratch/f/issues/01-a.md": "# 01: A\n\nStatus: resolved\n",
        ".scratch/f/issues/02-b.md": "# 02: B\n\nBlocked by: 03\n\nStatus: needs-triage\n",
        ".scratch/f/issues/03-c.md": "# 03: C\n\nStatus: ready-for-human\n",
        ".scratch/f/issues/04-d.md": "# 04: D\n\nStatus: needs-triage\n",
    }
    root = repository(tmp_path, files)
    step = route.decide(root, None)
    assert step.stage == "triage"
    assert step.command.startswith('agree ticket .scratch/f/issues/04-d.md "D"')
    assert "2 unblocked open ticket(s)" in step.why, "03 for the human, 04; 02 waits on 03"
    (root / ".scratch/f/issues/04-d.md").unlink()
    commit(root, "docs(tracker): drop 04")
    assert route.decide(root, None).command.startswith("agree ticket .scratch/f/issues/03-c.md")
    write(root, ".scratch/f/issues/03-c.md", "# 03: C\n\nStatus: resolved\n")
    write(root, ".scratch/f/issues/02-b.md", "# 02: B\n\nStatus: resolved\n")
    commit(root, "docs(tracker): all resolved")
    assert route.decide(root, None).stage == "expire"
    expire(root)
    assert route.decide(root, None).stage == "specify"
    assert route.decide(root, FakeGh(issues="[]")).stage == "specify", "a tracker is not triaged"


def test_local_ticket_numbers_repeat_across_features_so_branches_match_whole(
    tmp_path: Path,
) -> None:
    beta = ".scratch/f2/issues/01-beta.md"
    files = {
        **ADOPTED,
        ".scratch/f1/issues/01-alpha.md": "# 01: Alpha\n\nStatus: resolved\n",
        beta: "# 01: Beta\n\nStatus: ready-for-agent" + CONJECTURE,
    }
    root = repository(tmp_path, files)
    git(root, "switch", "-q", "-c", "feature/1-alpha")
    write(root, "src/a.py", "a = 1\n")
    commit(root, "feat(a): a")
    git(root, "switch", "-q", "main")
    git(root, "merge", "-q", "--no-ff", "feature/1-alpha", "-m", "Merge branch 'feature/1-alpha'")
    assert route.decide(root, None).stage == "expire"
    expire(root)
    assert route.decide(root, None).command == f"{route.FEATURE} {beta}"


def test_a_default_commit_merged_into_a_side_branch_is_no_feature_merge(tmp_path: Path) -> None:
    ticket = ".scratch/f/issues/05-gamma.md"
    files = {**ADOPTED, ticket: "# 05: Gamma\n\nStatus: ready-for-agent" + CONJECTURE}
    root = repository(tmp_path, files)
    git(root, "switch", "-q", "-c", "side")
    write(root, "s.txt", "s\n")
    commit(root, "chore: side")
    git(root, "switch", "-q", "main")
    write(root, "m.txt", "m\n")
    commit(root, "chore: main moves")
    git(root, "branch", "feature/5-gamma")
    git(root, "switch", "-q", "side")
    git(root, "merge", "-q", "--no-ff", "main", "-m", "Merge branch 'main' into side")
    git(root, "switch", "-q", "main")
    git(root, "merge", "-q", "--no-ff", "side", "-m", "Merge branch 'side'")
    assert route.merged_features(root, "main") == []
    assert route.decide(root, None).stage == "build"


def test_wontfix_is_closed_and_needs_info_is_not_for_triage(tmp_path: Path) -> None:
    files = {
        **ADOPTED,
        ".scratch/f/issues/01-a.md": "# 01: A\n\nStatus: wontfix\n",
        ".scratch/f/issues/02-b.md": "# 02: B\n\nStatus: needs-info\n",
    }
    root = repository(tmp_path, files)
    assert route.decide(root, None).stage == "specify"


def test_a_detached_head_counts_as_the_default_branch(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    git(root, "switch", "-q", "--detach")
    checkout = route.observe(root)
    assert checkout is not None
    assert checkout.on_default


def test_an_unfinished_init_is_run_again(tmp_path: Path) -> None:
    unfinished = STANZA + "\n## What this is\n\n<One paragraph: purpose, who it is for.>\n"
    root = repository(tmp_path, {"AGENTS.md": unfinished})
    step = route.decide(root, None)
    assert step.command == route.INIT
    assert "purpose" in step.why


def test_a_local_spec_without_tickets_is_split_next(tmp_path: Path) -> None:
    root = repository(tmp_path, {**ADOPTED, ".scratch/settle/spec.md": "# Settle" + CONJECTURE})
    step = route.decide(root, None)
    assert step.command == f"{route.TICKETS} .scratch/settle/spec.md"
    assert step.stage == "specify"
    write(root, ".scratch/settle/issues/01-parse.md", "# Parse\n\nStatus: resolved\n")
    commit(root, "docs: tickets")
    assert route.decide(root, None).stage == "expire", "a spec whose tickets are all done expires"
    expire(root)
    assert route.decide(root, None).command == route.SPEC


def test_a_spec_without_a_conjecture_is_stated_before_it_is_split(tmp_path: Path) -> None:
    spec = ".scratch/settle/spec.md"
    root = repository(tmp_path, {**ADOPTED, spec: "# Settle\n"})
    step = route.decide(root, None)
    assert step.command == f"{route.CONJECTURE} {spec}"
    assert step.then == f"{route.TICKETS} {spec}, then {route.FEATURE} <ticket>"
    assert step.stage == "specify"
    assert "inherit" in step.why
    write(root, spec, "# Settle" + CONJECTURE)
    commit(root, "docs: the conjecture")
    assert route.decide(root, None).command == f"{route.TICKETS} {spec}"


def test_missing_hooks_come_before_everything_a_commit_would_do(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(hooks_installed, "check", REAL_CHECK)
    root = repository(tmp_path, ADOPTED)
    write(root, "src/x.py", "x = 1\n")
    step = route.decide(root, None)
    assert step.stage == "hooks"
    assert "hooks_install.py" in step.command
    assert step.then == route.NEXT
    assert "skip tier 0" in step.why
    install_hooks(root)
    assert route.decide(root, None).stage == "change"


def test_a_repository_not_yet_adopted_is_not_asked_for_hooks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(hooks_installed, "check", REAL_CHECK)
    root = repository(tmp_path, {"README.md": "# A\n"})
    assert route.decide(root, None).stage == "init"


def test_several_tickets_with_a_conjecture_route_to_the_drain(tmp_path: Path) -> None:
    files = {
        **ADOPTED,
        ".scratch/f/issues/01-a.md": "# 01: A\n\nStatus: ready-for-agent" + CONJECTURE,
        ".scratch/f/issues/02-b.md": "# 02: B\n\nBlocked by: 01\n\nStatus: ready-for-agent"
        + CONJECTURE,
        ".scratch/f/issues/03-c.md": "# 03: C\n\nStatus: ready-for-agent\n\nBody.\n",
    }
    root = repository(tmp_path, files)
    step = route.decide(root, None)
    assert (step.command, step.stage) == (route.FEATURE, "drain")
    assert step.why.startswith("2 agent-ready tickets state a conjecture")
    assert step.then.startswith("the drain's one report")
    (root / ".scratch/f/issues/02-b.md").unlink()
    commit(root, "docs(tracker): one ticket left with a conjecture")
    assert route.decide(root, None).command == f"{route.FEATURE} .scratch/f/issues/01-a.md"


def test_an_answer_that_became_a_habit_is_offered_after_the_three_lines(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(tmp_path, {"README.md": "# A\n"})
    row = "2026-11-12\tadopt\tadopt.tools\ttooling\tyes\n"
    write(root, ".ratchet/questions.tsv", "date\tskill\tkey\tkind\trecommended\n" + row * 3)
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    out = capsys.readouterr().out.splitlines()
    assert len(out) == 4
    assert out[3].startswith("also: you have taken the recommendation for `adopt.tools` 3 times")
    assert route.main(["route", "--root", str(root), "--offline", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["also"]) == 1


def test_a_plugin_newer_than_the_pin_is_offered_as_the_upgrade(tmp_path: Path, capsys: Out) -> None:
    older = f"- Ratchet plugin: 0.0.1 at {'0' * 40}\n"
    root = repository(tmp_path, {**ADOPTED, "docs/process/binding.md": BINDING.replace(PIN, older)})
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    out = capsys.readouterr().out.splitlines()
    assert out[3].startswith("also: the Ratchet plugin in use is ")
    assert ", newer than the 0.0.1 the binding pins: run `python3 " in out[3]
    assert out[3].endswith(
        "/scripts/upgrade.py --apply`, which moves the pin, the workflow refs and the permission"
        " rules together"
    )
    write(root, "docs/process/binding.md", BINDING)
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert len(capsys.readouterr().out.splitlines()) == 3


OWES = (
    "- Application types: service\n- Life events: {events}\n\n## Gates\n\n"
    "| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n"
    "| survives failing dependencies | later: code:outbound-call | 1 | | `just faults` |\n"
    "| backup restores | later: life:irreplaceable-data | weekly | | `just restore` |\n\n"
    "## Triggers\n\n| Kind | Paths | Pattern |\n| --- | --- | --- |\n"
    "| outbound-call | `src/**/*.py` | `requests\\.get\\(` |\n"
)


SIGNS = (
    "\n## Life event signs\n\n| Event | Paths |\n| --- | --- |\n"
    "| deployed | `launch.cfg, deploy/**` |\n| irreplaceable-data | none: nothing marks it here |\n"
)


def owing(tmp_path: Path, events: str = "none", **files: str) -> Path:
    binding = BINDING + OWES.format(events=events) + SIGNS
    return repository(tmp_path, {**ADOPTED, "docs/process/binding.md": binding, **files})


def test_an_owed_safeguard_comes_first_and_offers_the_build_beside_it(tmp_path: Path) -> None:
    root = owing(tmp_path)
    assert route.decide(root, None).command == route.SPEC
    write(root, "src/a.py", "import requests\nrequests.get('http://x')\n")
    commit(root, "feat: the first outbound call")
    step = route.decide(root, None)
    assert step == route.Step(
        route.SAFEGUARD,
        "`outbound-call` has arrived (1 instance) and owes survives failing dependencies."
        f" Or carry on with {route.SPEC}: the change that brought the kind was free,"
        " one that adds another waits for this",
        route.SPEC,
        "safeguard",
    )
    write(root, "src/b.py", "requests.get('a')\nrequests.get('b')\n")
    commit(root, "feat: two more")
    assert "(3 instances)" in route.decide(root, None).why


ARCHITECTURE_OWED = (
    '[[owed]]\nrule = "architecture"\npath = "docs/process/binding.md"\n'
    'problem = "the Architecture section declares no part"\nsince = "0.12.0"\n'
)


def test_an_owed_architecture_comes_next_and_offers_the_build_beside_it(tmp_path: Path) -> None:
    root = owing(tmp_path, **{"quality/owed.toml": ARCHITECTURE_OWED})
    step = route.decide(root, None)
    assert step.command == route.ARCHITECTURE
    assert step.why.startswith("the architecture is owed since the upgrade to 0.12.0:")
    assert step.why.endswith(f"Or carry on with {route.SPEC}: nothing is red for it")
    assert (step.then, step.stage) == (route.SPEC, "architecture")
    other = ARCHITECTURE_OWED.replace('"architecture"', '"bites"')
    assert route.decide(owing(tmp_path / "b", **{"quality/owed.toml": other}), None).command == (
        route.SPEC
    )


def test_a_safeguard_names_an_owed_architecture_then(tmp_path: Path) -> None:
    root = owing(tmp_path, **{"quality/owed.toml": ARCHITECTURE_OWED})
    write(root, "src/a.py", "import requests\nrequests.get('http://x')\n")
    commit(root, "feat: the first outbound call")
    step = route.decide(root, None)
    assert (step.command, step.then) == (route.SAFEGUARD, route.ARCHITECTURE)
    assert step.why.endswith(
        f"Or carry on with {route.SPEC}: the change that brought the kind was free,"
        " one that adds another waits for this"
    )


def test_a_declared_event_owes_its_rows_and_is_never_red(tmp_path: Path) -> None:
    root = owing(tmp_path, events="irreplaceable-data", **{"GLOSSARY.md": "# <project>\n"})
    step = route.decide(root, None)
    assert step.command == route.SAFEGUARD
    assert step.why == (
        "the declared life event `irreplaceable-data` owes backup restores."
        f" Or carry on with {route.GRILL}: a declared event is never red"
    )
    assert step.then == route.GRILL


def test_a_sign_of_an_undeclared_event_is_proposed_until_the_owner_declines_it(
    tmp_path: Path, capsys: Out
) -> None:
    root = owing(tmp_path, **{"launch.cfg": "app = 'a'\n"})
    assert route.event_proposals(root) == [
        (
            "`launch.cfg` is a sign that the project is `deployed` (it runs somewhere people other"
            f" than the owner can reach): if it is, type `{route.SAFEGUARD} deployed`; if not yet,"
            " say so and it is not proposed again until a new sign of it appears"
        )
    ]
    assert route.main(["route", "--root", str(root), "--offline", "--decline", "deployed"]) == 0
    assert "not proposed again" in capsys.readouterr().out
    assert route.event_proposals(root) == []
    write(root, "deploy/app.yaml", "kind: x\n")
    assert route.event_proposals(root)[0].startswith("`deploy/app.yaml` is a sign")
    assert route.main(["route", "--root", str(root), "--offline", "--decline", "deployed"]) == 0
    capsys.readouterr()
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())


def test_a_declared_event_and_an_unadopted_tree_propose_nothing(
    tmp_path: Path, capsys: Out
) -> None:
    root = owing(tmp_path, events="deployed", **{"launch.cfg": "app = 'a'\n"})
    assert route.event_proposals(root) == []
    assert route.main(["route", "--root", str(root), "--decline", "deployed"]) == 2
    assert "nothing to decline" in capsys.readouterr().out
    loose = repository(tmp_path / "loose", {"launch.cfg": "app = 'a'\n"})
    assert route.event_proposals(loose) == []
    write(root, ".ratchet/events.tsv", "date\tevent\tsign\tanswer\nshort row\n")
    assert route.declined_signs(root) == set()


def test_a_compound_owed_row_is_said_by_its_code_kind(tmp_path: Path) -> None:
    binding = BINDING + OWES.format(events="deployed").replace(
        "later: code:outbound-call", "later: life:deployed and code:outbound-call"
    )
    root = repository(tmp_path, {**ADOPTED, "docs/process/binding.md": binding})
    write(root, "src/a.py", "import requests\nrequests.get('http://x')\n")
    commit(root, "feat: the first outbound call")
    step = route.decide(root, None)
    assert step.why.startswith(
        "`outbound-call` has arrived (1 instance) and owes survives failing dependencies"
    )
    assert "the change that brought the kind was free" in step.why


def test_a_file_written_for_outside_contributors_is_a_sign_of_depended_on(tmp_path: Path) -> None:
    root = owing(tmp_path, **{"CONTRIBUTING.md": "# How\n", "README.md": "# A\n"})
    [line] = route.event_proposals(root)
    assert line.startswith("`CONTRIBUTING.md` is a sign that the project is `depended-on`")
    assert f"type `{route.SAFEGUARD} depended-on`" in line
    assert route.event_proposals(owing(tmp_path / "plain", **{"README.md": "# A\n"})) == []


SIZE_BLOCK = {
    "verdict": "blocked",
    "verdictForcedBy": [
        (
            "too large: 1067 lines after the implementation, over two thirds of the change-size"
            " ceiling of 1500, with the review still to come"
        )
    ],
    "tooLarge": {"stage": "the implementation", "lines": 1067, "ceiling": 1500},
    "openQuestions": [],
    "guardEdits": [],
}


def parked(root: Path, result: dict[str, object], *, stash: bool = True) -> None:
    if stash:
        git(root, "switch", "-q", "-c", "feature/2-b")
        write(root, "docs/features/b/spec.md", "draft\n")
        git(root, "stash", "push", "-q", "-u", "-m", "feature/2-b: blocked run")
        git(root, "switch", "-q", "main")
    out = root / "result.json"
    out.write_text(json.dumps(result), encoding="utf-8")
    argv = ["drain", "close", HELD, "--outcome", "parked", "--result", str(out)]
    assert drain.main([*argv, "--root", str(root), "--offline"]) == 0
    out.unlink()


def held_root(tmp_path: Path) -> Path:
    return repository(tmp_path, {**ADOPTED, HELD: HELD_TEXT})


def test_a_ticket_parked_as_too_large_names_the_split_not_questions_or_a_rerun(
    tmp_path: Path,
) -> None:
    root = held_root(tmp_path)
    parked(root, SIZE_BLOCK)
    step = route.decide(root, None)
    assert step.stage == "blocked-run"
    assert step.command.startswith(f"change the criteria of ticket {HELD}")
    assert "to-tickets" not in step.command, "the agent splits by size, not the owner"
    assert "questions" not in step.command
    assert "1067 lines" in step.why
    git(root, "stash", "drop", "-q")
    after = route.decide(root, None)
    assert after.stage == "blocked-run", "the drain's hold outlives the stash"
    assert after.command == step.command


def test_a_held_ticket_is_released_by_changing_its_text(tmp_path: Path) -> None:
    root = held_root(tmp_path)
    parked(root, SIZE_BLOCK, stash=False)
    assert route.decide(root, None).stage == "blocked-run"
    write(root, HELD, HELD_TEXT + "\nSplit: the first half only.\n")
    commit(root, "docs(tracker): narrow the ticket")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"


GUARD_BLOCK = {"verdict": "blocked", "guardEdits": [{"path": "guards/x", "edit": "y"}]}


def test_a_ticket_parked_for_guard_edits_is_released_when_they_land_and_not_before(
    tmp_path: Path,
) -> None:
    root = held_root(tmp_path)
    parked(root, GUARD_BLOCK, stash=False)
    before = route.decide(root, None)
    assert "land the guard edits" in before.command
    write(root, "unrelated.txt", "x\n")
    commit(root, "chore: an unrelated change")
    assert route.decide(root, None).command == before.command
    assert [e.state for e in drain.plan(drain.Drain(root, None)).tickets] == ["held"]
    write(root, "guards/x", "the edit\n")
    commit(root, "chore(method): the guard edit the run named")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"
    states = [e.state for e in drain.plan(drain.Drain(root, None)).tickets]
    assert states == ["buildable"]


ASKED_AND_GUARDED = {**GUARD_BLOCK, "openQuestions": [{"question": "which way?"}]}


def test_the_answer_releases_the_questions_of_a_park_and_leaves_its_guard_edits_held(
    tmp_path: Path,
) -> None:
    root = held_root(tmp_path)
    parked(root, ASKED_AND_GUARDED, stash=False)
    assert route.decide(root, None).command.startswith(
        f"answer the open questions the run of {HELD}"
    )
    write(root, HELD, HELD_TEXT + "\n## Answers\n\nQ: which way? A: this one.\n")
    commit(root, "docs(tracker): the owner's answer")
    step = route.decide(root, None)
    assert step.command.startswith(f"land the guard edits the run of {HELD} named")
    assert "answer" not in step.command
    assert [e.state for e in drain.plan(drain.Drain(root, None)).tickets] == ["held"]
    write(root, "guards/x", "the edit\n")
    commit(root, "chore(method): the guard edit the run named")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"


def test_landing_the_guard_edits_of_a_park_leaves_its_questions_held(tmp_path: Path) -> None:
    root = held_root(tmp_path)
    parked(root, ASKED_AND_GUARDED, stash=False)
    write(root, "guards/x", "the edit\n")
    commit(root, "chore(method): the guard edit the run named")
    step = route.decide(root, None)
    assert step.command == f"answer the open questions the run of {HELD} named, on the ticket"


def owner_branch(root: Path, name: str, *, described: bool = True) -> None:
    branch(root, name)
    write(root, "docs/process/gate.md", "the gate, changed\n")
    if described:
        write(root, f"{route.CHANGES}/{name.replace('/', '-')}.md", "## Summary\n\nThe gate.\n")
    commit(root, "fix(gates): the change the run asked for")
    git(root, "checkout", "-q", "main")


def test_a_branch_whose_merge_is_the_owners_is_named_from_the_default_branch(
    tmp_path: Path,
) -> None:
    root = held_root(tmp_path)
    write(root, "guards/manifest.toml", MANIFEST)
    commit(root, "chore(method): the manifest")
    owner_branch(root, "fix/gate")
    step = route.decide(root, None)
    assert step.stage == "owner-merge"
    assert step.command == "`git switch main && git merge --no-ff fix/gate`, typed by the owner"
    assert "the merge judge leaves branch `fix/gate` to the owner" in step.why
    assert "`just merge fix/gate` prints every reason" in step.why
    git(root, "remote", "add", "origin", "https://example.invalid/r.git")
    assert route.decide(root, None) == step, "a forge reads the branch as no forge does"
    git(root, "merge", "-q", "--no-ff", "--no-edit", "fix/gate")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"


@pytest.mark.parametrize(
    ("name", "described", "noted"),
    [
        ("fix/gate", False, False),
        ("feature/9-gate", True, False),
        ("queue/gate", True, True),
        ("formal/upkeep-1", True, False),
    ],
    ids=["no change description", "a feature branch", "a drain note", "a formal round"],
)
def test_a_branch_abandoned_or_owned_by_a_run_is_not_named_for_the_owners_merge(
    tmp_path: Path, name: str, *, described: bool, noted: bool
) -> None:
    root = held_root(tmp_path)
    write(root, "guards/manifest.toml", MANIFEST)
    commit(root, "chore(method): the manifest")
    owner_branch(root, name, described=described)
    if noted:
        queue_notes.write_note(queue_notes.note_path(root, name), {"outcome": "waits"})
    assert route.owner_branch_waiting(route.observe(root)) is None


def test_a_branch_the_merge_judge_passes_is_not_named_for_the_owners_merge(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = held_root(tmp_path)
    owner_branch(root, "fix/gate")
    monkeypatch.setattr(route.merge_ready, "judge", lambda *_args: [])
    assert route.owner_branch_waiting(route.observe(root)) is None


def test_a_guard_hold_with_no_base_commit_is_released_by_the_ticket_and_not_by_landing(
    tmp_path: Path,
) -> None:
    root = held_root(tmp_path)
    parked(root, GUARD_BLOCK, stash=False)
    path = queue_notes.note_path(root, "feature/2-b")
    note = queue_notes.loaded(path.read_text(encoding="utf-8"))
    assert isinstance(note.pop("base"), str)
    queue_notes.write_note(path, note)
    step = route.decide(root, None)
    assert step.command.startswith(f"change ticket {HELD}")
    assert "land the guard edits the run" not in step.command
    write(root, "guards/x", "the edit\n")
    commit(root, "chore(method): the guard edit the run named")
    assert route.decide(root, None).command == step.command, "landing the edits frees nothing"
    write(root, HELD, HELD_TEXT + "\nSplit: the first half only.\n")
    commit(root, "docs(tracker): change the ticket")
    assert route.decide(root, None).command == f"{route.FEATURE} {HELD}"


def test_a_guard_hold_with_no_base_commit_says_landing_the_edits_frees_nothing(
    tmp_path: Path,
) -> None:
    root = held_root(tmp_path)
    parked(root, GUARD_BLOCK, stash=False)
    path = queue_notes.note_path(root, "feature/2-b")
    note = queue_notes.loaded(path.read_text(encoding="utf-8"))
    assert isinstance(note.pop("base"), str)
    queue_notes.write_note(path, note)
    assert "so landing frees nothing" in route.decide(root, None).command


@pytest.mark.parametrize(
    ("result", "named", "absent"),
    [
        ({"openQuestions": [{"question": "which?"}]}, "answer the open questions", "guard"),
        ({"guardEdits": [{"path": "guards/x", "edit": "y"}]}, "land the guard edits", "to-tickets"),
        (
            {"openQuestions": [{"question": "q"}], "tooLarge": {"lines": 1}},
            "change the criteria",
            "",
        ),
        ({}, "change ticket", "to-tickets"),
    ],
    ids=["questions", "guard edits", "several", "no kind"],
)
def test_each_kind_of_hold_names_the_step_that_releases_it(
    tmp_path: Path, *, result: dict[str, object], named: str, absent: str
) -> None:
    root = held_root(tmp_path)
    parked(root, {"verdict": "blocked", **result}, stash=False)
    step = route.decide(root, None)
    assert named in step.command
    assert not absent or absent not in step.command
    assert step.command != f"{route.FEATURE} {HELD}"
    assert step.then.startswith(route.FEATURE)


def test_a_ticket_held_for_a_safeguard_names_it_until_it_is_bound(
    tmp_path: Path, capsys: Out
) -> None:
    binding = BINDING + OWES.format(events="none").removeprefix("- Application types: service\n")
    files = {"docs/process/binding.md": binding, HELD: HELD_TEXT, "src/b.py": "requests.get(1)\n"}
    root = repository(tmp_path, {**ADOPTED, **files})
    write(root, "src/b.py", "requests.get(1)\nrequests.get(2)\n")
    capsys.readouterr()
    assert triggers.main(["triggers", "--root", str(root), "--base", "HEAD"]) == 1
    printed = capsys.readouterr().out
    git(root, "checkout", "--", "src/b.py")
    parked(root, {"verdict": "blocked", "checkOutput": printed}, stash=False)
    checkout = route.observe(root)
    assert checkout is not None
    step = route.ticket_step(root, None, checkout)
    assert f"run {route.SAFEGUARD} for outbound-call" in step.command
    write(root, "docs/process/binding.md", binding.replace("later: code:outbound-call", "a lint"))
    commit(root, "chore(method): safeguard outbound calls")
    assert route.ticket_step(root, None, checkout).command == f"{route.FEATURE} {HELD}"


ASK_GUARD = "ask this session to make the guard edits with you here; their merge is yours"


def test_a_parked_ticket_offers_the_guard_edits_to_the_session_only_for_a_guard_hold(
    tmp_path: Path,
) -> None:
    guarded = held_root(tmp_path / "guard")
    parked(guarded, GUARD_BLOCK, stash=False)
    step = route.decide(guarded, None)
    assert step.then == f"{route.FEATURE}, or {ASK_GUARD}"
    sized = held_root(tmp_path / "size")
    parked(sized, SIZE_BLOCK, stash=False)
    assert route.decide(sized, None).then == route.FEATURE


@pytest.mark.parametrize("holds", [[queue_notes.GUARD], [queue_notes.QUESTIONS]])
def test_a_stashed_blocked_run_offers_the_guard_edits_only_when_its_note_records_them(
    tmp_path: Path, holds: list[str]
) -> None:
    root = held_root(tmp_path)
    ticket = route.agent_ready(root, None)[0][0]
    note = {"digest": queue_notes.digest(ticket), "base": queue_notes.tip(root), "holds": holds}
    queue_notes.write_note(queue_notes.note_path(root, "feature/2-b"), note)
    blocked(root)
    step = route.decide(root, None)
    assert step.stage == "blocked-run"
    assert "feature/2-b: blocked run" in step.command
    assert step.then == f"{route.FEATURE} {HELD}" + (
        f", or {ASK_GUARD}" if queue_notes.GUARD in holds else ""
    )


def test_a_note_without_a_hold_leaves_the_ticket_buildable(tmp_path: Path) -> None:
    root = held_root(tmp_path)
    assert queue_notes.holds_of({"verdict": "approve"}) == []
    ticket = route.agent_ready(root, None)[0][0]
    assert route.drain_hold(root, ticket) is None


def test_an_adoption_that_stopped_is_resumed_before_the_hooks_are_installed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(hooks_installed, "check", REAL_CHECK)
    template = "# Binding\n\n- Ratchet plugin: <X.Y.Z> at <ratchet-sha>\n- Default branch: `main`\n"
    root = repository(tmp_path, {**ADOPTED, "docs/process/binding.md": template})
    git(root, "switch", "-q", "-c", "adopt-ratchet")
    for _ in range(2):
        step = route.decide(root, None)
        assert (step.command, step.stage) == (route.ADOPT, "adopt")
        assert "no plugin pin" in step.why
    write(root, "docs/process/binding.md", BINDING)
    commit(root, "chore(method): adopt, the pin")
    assert route.decide(root, None).stage == "hooks"


def test_a_repository_with_no_default_branch_commit_has_no_tip(tmp_path: Path) -> None:
    git(tmp_path, "init", "-q")
    assert queue_notes.tip(tmp_path) is None
    assert not queue_notes.caused(tmp_path, {"causes": ["a"], "base": "b"})


def test_rows_an_upgrade_left_owed_for_an_agent_come_first_and_ask_the_owner_nothing(
    tmp_path: Path,
) -> None:
    root = owing(tmp_path)
    assert route.fill_step(root) is None
    write(
        root,
        "quality/owed.toml",
        owed.render([owed.Entry("docs/process/binding.md", "pins", "has no section", "0.12.0")]),
    )
    commit(root, "chore: the upgrade")
    step = route.decide(root, None)
    assert (step.command, step.stage) == (route.FILL, "fill")
    assert "nothing asks you" in step.why
    assert "pins" in step.why
    write(root, "src/a.py", "import requests\nrequests.get('http://x')\n")
    commit(root, "feat: the first outbound call")
    assert route.decide(root, None).command == route.FILL


def test_a_branch_merged_into_the_default_branch_is_left_by_a_switch_not_merged_again(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path, ADOPTED)
    branch(root, "chore/adopt-ratchet")
    write(root, "notes.md", "x\n")
    commit(root, "chore: adopt")
    assert route.decide(root, None).command == "`just merge chore/adopt-ratchet`"
    git(root, "update-ref", "refs/heads/main", "HEAD")
    for gh in (None, FakeGh(pr=None)):
        step = route.decide(root, gh)
        assert (step.command, step.why, step.then, step.stage) == (
            "git switch main",
            "`main` holds every commit of branch `chore/adopt-ratchet`, so it has nothing to merge",
            "/ratchet:next",
            "switch",
        )
    git(root, "remote", "add", "origin", str(root))
    assert route.decide(root, None).command == route.PULL_REQUEST


def test_a_branch_the_merge_entry_point_merged_is_not_merged_again(tmp_path: Path) -> None:
    bound = binding().replace("# Binding\n", f"# Binding\n\n{PIN}\n- Default branch: `main`\n", 1)
    adopted = {**BASE, **ADOPTED, "docs/process/binding.md": bound}
    repository(tmp_path, adopted)
    branch(tmp_path, FEATURE)
    write(tmp_path, "b", "the branch's\n")
    commit(tmp_path, "feat(thing): the change")
    assert merge_ready.write_record(tmp_path, json.dumps(VERDICT)) == 0
    commit(tmp_path, "docs(thing): the verdict record")
    assert route.decide(tmp_path, None).command == f"`just merge {FEATURE}`"
    assert merge.main(["merge", FEATURE, "--root", str(tmp_path)]) == 0
    assert git(tmp_path, "rev-parse", "--abbrev-ref", "HEAD") == "main"
    assert route.decide(tmp_path, None).command != f"`just merge {FEATURE}`"


def test_a_branch_cut_from_the_default_tip_is_not_called_merged(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    branch(root, "feature/1-a")
    step = route.decide(root, None)
    assert (step.command, step.stage) == ("git switch main", "switch")
    assert step.why == (
        "`main` holds every commit of branch `feature/1-a`, so it has nothing to merge"
    )
    assert "merged" not in step.why


def test_a_dirty_tree_on_a_merged_branch_is_finished_before_the_switch(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    branch(root, "chore/adopt-ratchet")
    write(root, "notes.md", "x\n")
    commit(root, "chore: adopt")
    git(root, "update-ref", "refs/heads/main", "HEAD")
    write(root, "more.md", "y\n")
    step = route.decide(root, None)
    assert step.stage == "change"
    assert step.why == "the working tree has uncommitted changes"


def test_a_switch_past_its_removal_date_is_named_beside_the_step(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    assert route.expired_switches(root) == []
    (root / "flags.toml").write_text(
        '[[flag]]\nkey = "old-checkout"\nowner = "o"\ndefault = false\n'
        'remove-by = 2000-01-01\nreason = "Hidden until the owner switches it on."\n'
        '[[flag]]\nkey = "new-search"\nowner = "o"\ndefault = false\n'
        'remove-by = 2999-01-01\nreason = "Hidden until the owner switches it on."\n',
        encoding="utf-8",
    )
    [line] = route.expired_switches(root)
    assert "flag 'old-checkout'" in line
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [x for x in capsys.readouterr().out.splitlines() if x.startswith("also:")]
    assert len(also) == 1
    assert "old-checkout" in also[0]


def test_a_spec_whose_tickets_exist_is_not_split_again(tmp_path: Path) -> None:
    spec = ".scratch/settle/spec.md"
    waiting = ".scratch/settle/issues/01-a.md"
    files = {**ADOPTED, spec: "# Settle\n", waiting: "# 01: A\n\nStatus: needs-info\n"}
    root = repository(tmp_path, files)
    step = route.decide(root, None)
    assert spec not in step.command
    assert step.command == route.SPEC


def test_a_ticket_text_the_note_recorded_after_the_run_forked_does_not_release_it(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path, {**ADOPTED, "guards/manifest.toml": MANIFEST, HELD: HELD_TEXT})
    blocked(root)
    edited = HELD_TEXT + "\nThe owner's wording.\n"
    write(root, HELD, edited)
    commit(root, "docs(ticket): reword the ticket")
    queue_notes.write_note(
        queue_notes.note_path(root, "feature/2-b"),
        {
            "digest": queue_notes.digest(route.preflight.local_ticket(HELD, edited)),
            "base": queue_notes.tip(root),
        },
    )
    assert route.decide(root, None).stage == "blocked-run"


def test_a_blocked_run_of_one_feature_does_not_hold_the_same_number_in_another(
    tmp_path: Path,
) -> None:
    beta = ".scratch/f2/issues/01-beta.md"
    files = {
        **ADOPTED,
        "guards/manifest.toml": MANIFEST,
        ".scratch/f1/issues/01-alpha.md": "# 01: Alpha\n\nStatus: ready-for-agent" + CONJECTURE,
        beta: "# 01: Beta\n\nStatus: ready-for-agent" + CONJECTURE,
    }
    root = repository(tmp_path, files)
    blocked(root, "feature/1-alpha")
    assert route.decide(root, None).command == f"{route.FEATURE} {beta}"


def test_loop_wait_is_surfaced_with_median_and_range_until_budget_is_set(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(
        tmp_path,
        {
            **ADOPTED,
            "quality/thresholds.toml": "[ceilings.change]\nproduct_files = 25\n",
            "justfile": 'tier1_gates := "test"\n',
        },
    )
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "loop.wait" in also[0]
    assert (
        "When you ask for a check on a small change, how long will you wait for the answer?"
        in (also[0])
    )
    assert "under the median makes every check red until the loop is narrowed" in also[0]

    times = [100.0 + i * 10.0 for i in range(12)]
    records = [
        {
            "kind": "tier",
            "seconds": t,
            "status": "green",
            "judgement": "not judged",
            "reason": "no budget is declared",
        }
        for t in times
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in records) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "120.0s to 210.0s" in also[0]
    assert "median 165.0s" in also[0]

    write(root, "quality/thresholds.toml", "[ceilings.loop]\nseconds = 300\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert also == []


def test_three_consecutive_not_judged_runs_surface_for_machine_and_unread(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(
        tmp_path,
        {**ADOPTED, "quality/thresholds.toml": "[ceilings.loop]\nseconds = 300\n"},
    )
    two_machine = [
        {
            "kind": "tier",
            "seconds": 350.0,
            "judgement": "not judged",
            "reason": "the machine explains the time",
        },
        {
            "kind": "tier",
            "seconds": 360.0,
            "judgement": "not judged",
            "reason": "the machine explains the time",
        },
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in two_machine) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())

    three_machine = [
        *two_machine,
        {
            "kind": "tier",
            "seconds": 370.0,
            "judgement": "not judged",
            "reason": "the machine explains the time",
        },
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in three_machine) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "3 runs in a row" in also[0]
    assert "machine explains the time" in also[0]
    assert "owner" in also[0]

    three_unread = [
        {
            "kind": "tier",
            "seconds": None,
            "judgement": "not judged",
            "reason": "the run's times could not be read",
            "missing": "timing-tier0 artifact",
        }
        for _ in range(3)
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in three_unread) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "3 runs in a row" in also[0]
    assert "timing-tier0 artifact" in also[0]

    three_unread_default = [
        {
            "kind": "tier",
            "seconds": None,
            "judgement": "not judged",
            "reason": "the run's times could not be read",
        }
        for _ in range(3)
    ]
    write(
        root,
        ".ratchet/timing.jsonl",
        "\n".join(json.dumps(r) for r in three_unread_default) + "\n",
    )
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "actions: read" in also[0]

    three_no_budget = [
        {
            "kind": "tier",
            "seconds": 10.0,
            "judgement": "not judged",
            "reason": "no budget is declared",
        }
        for _ in range(3)
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in three_no_budget) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())


def test_lowering_offers_are_surfaced_as_non_blocking_proposals(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(
        tmp_path,
        {
            **ADOPTED,
            "quality/thresholds.toml": (
                "[ceilings.loop]\nseconds = 300\n\n[ceilings.seconds]\nbite-all = 100\nlint = 20\n"
            ),
        },
    )
    records = [
        *({"key": "bite-all", "seconds": 10.0, "status": "green", "exit": 0} for _ in range(5)),
        *({"key": "lint", "seconds": 15.0, "status": "green", "exit": 0} for _ in range(5)),
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in records) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "ceilings.seconds.bite-all" in also[0]
    assert "100s" in also[0]
    assert "13s" in also[0]
    assert "5 green runs" in also[0]
    assert "just budget bite-all --set" in also[0]


def test_tier2_red_on_time_alone_names_gate_time_machine_and_way_out(
    tmp_path: Path, capsys: Out
) -> None:
    root = repository(
        tmp_path,
        {
            **ADOPTED,
            "quality/thresholds.toml": (
                "[ceilings.loop]\nseconds = 300\n\n[ceilings.seconds]\nmutation = 60\n"
            ),
            "justfile": 'tier2_gates := "mutation bite-all"\n',
        },
    )
    red_run = [
        {
            "key": "mutation",
            "tier": "tier2",
            "seconds": 95.0,
            "ceiling": 60.0,
            "status": "red",
            "exit": 0,
            "m": 1.02,
            "machine_read": True,
            "run": "deep-1",
        },
        {
            "key": "bite-all",
            "tier": "tier2",
            "seconds": 20.0,
            "ceiling": 120.0,
            "status": "green",
            "exit": 0,
            "m": 1.02,
            "machine_read": True,
            "run": "deep-1",
        },
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in red_run) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "mutation" in also[0]
    assert "95.0s of 60s" in also[0]
    assert "the machine explains none of it" in also[0]
    assert "every gate passed" in also[0]
    assert "raising the ceiling is an owner's record" in also[0]
    assert "move it to tier 2" not in also[0]

    failed_run = [
        *red_run,
        {
            "key": "mutation",
            "tier": "tier2",
            "seconds": 95.0,
            "ceiling": 60.0,
            "status": "failed",
            "exit": 1,
            "m": 1.0,
            "machine_read": True,
            "run": "deep-2",
        },
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in failed_run) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())

    excused_run = [
        {
            "key": "mutation",
            "seconds": 95.0,
            "ceiling": 60.0,
            "status": "red",
            "exit": 0,
            "m": 2.0,
            "machine_read": True,
            "run": "deep-3",
        }
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in excused_run) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())

    green_run = [
        *red_run,
        {
            "key": "mutation",
            "tier": "tier2",
            "seconds": 40.0,
            "ceiling": 60.0,
            "status": "green",
            "exit": 0,
            "m": 1.0,
            "machine_read": True,
            "run": "deep-4",
        },
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in green_run) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())

    no_run_partial = [
        {"key": "lint", "seconds": 99.0, "ceiling": 10.0, "status": "red", "exit": 0},
        {
            "key": "mutation",
            "seconds": 120.0,
            "ceiling": 60.0,
            "status": "red",
            "exit": 0,
            "m": 1.2,
            "machine_read": True,
        },
        {
            "key": "bite-all",
            "seconds": "bad",
            "ceiling": 60.0,
            "status": "red",
            "exit": 0,
        },
        {
            "key": "e2e",
            "tier": "tier2",
            "seconds": 90.0,
            "ceiling": 60.0,
            "status": "red",
            "exit": 0,
            "machine_read": False,
        },
    ]
    write(root, ".ratchet/timing.jsonl", "\n".join(json.dumps(r) for r in no_run_partial) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 2
    assert any("mutation" in line and "the machine explains 20.0s of it" in line for line in also)
    assert any("e2e" in line and "the machine could not be read" in line for line in also)


def test_slow_unnarrowed_bite_surfaces_as_actionable_route_proposal(
    tmp_path: Path, capsys: Out
) -> None:
    files = {
        **ADOPTED,
        "quality/thresholds.toml": (
            "[ceilings.loop]\nseconds = 300\n\n[ceilings.seconds]\ntier0 = 10\n"
        ),
        "quality/bites.toml": (
            '[[bite]]\ngate = "build"\nname = "missing symbol"\n'
            'write = { path = "src/bad", content = "bad" }\nexpect = "error"\n'
        ),
    }
    root = repository(tmp_path, files)
    fault = {
        "kind": "fault",
        "gate": "build",
        "bite": "missing symbol",
        "seconds": 42.5,
        "narrowed": False,
    }
    write(root, ".ratchet/timing.jsonl", json.dumps(fault) + "\n")
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert len(also) == 1
    assert "build" in also[0]
    assert "missing symbol" in also[0]
    assert "42.5s" in also[0]
    assert "10s" in also[0]
    assert "args" in also[0]
    assert "whole" in also[0]

    write(
        root,
        "quality/bites.toml",
        files["quality/bites.toml"] + 'args = ["src/entry"]\n',
    )
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())

    write(
        root,
        "quality/bites.toml",
        files["quality/bites.toml"] + 'whole = "must compile whole project"\n',
    )
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    assert not any(line.startswith("also:") for line in capsys.readouterr().out.splitlines())


def test_route_proposes_sharding_when_tier2_gate_approaches_ceiling(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    files = {
        "AGENTS.md": "# Agents\n<!-- ratchet:method -->\n",
        "docs/process/binding.md": (
            "# Binding\n\n## Gates\n\n"
            "| Question | Tool | Tier | Threshold source | Entry point |\n"
            "| --- | --- | --- | --- | --- |\n"
            "| full mutation | mutator | 2 | `quality/mutation-register.toml` | `just mutation` |\n"
            "\n## Speed\n\n- Shards: 1\n"
        ),
        "quality/thresholds.toml": "[ceilings.seconds]\ntier2 = 100\n",
    }
    root = repository(tmp_path, files)
    write(
        root,
        ".ratchet/timing.jsonl",
        json.dumps({"key": "mutation", "seconds": 85.0, "exit": 0}) + "\n",
    )
    assert route.main(["route", "--root", str(root), "--offline"]) == 0
    also = [line for line in capsys.readouterr().out.splitlines() if line.startswith("also:")]
    assert any("mutation" in line and "tier2_sharded" in line for line in also)


def test_tracker_skips_parent_specs_and_caches_repeated_issue_views(tmp_path: Path) -> None:
    root = repository(tmp_path, ADOPTED)
    parent_body = "Parent spec." + CONJECTURE
    child_one = "## Parent\n\n- #32\n\nChild one."
    child_two = "## Parent\n\n- #32\n\n## Blocked by\n\n- #53\n\nChild two."
    listed = json.dumps(
        [
            {
                "number": 32,
                "title": "Spec",
                "body": parent_body,
                "labels": [{"name": "ready-for-agent"}],
            },
            {"number": 53, "title": "First", "body": child_one},
            {"number": 54, "title": "Second", "body": child_two},
        ]
    )
    gh = FakeGh(issues=listed)
    step = route.decide(root, gh)
    assert step.command == route.FEATURE
    assert "2 agent-ready tickets" in step.why
    assert [call for call in gh.calls if call[:2] == ["issue", "view"]] == []

    unlisted_parent = FakeGh(
        issues=issues((53, "First", child_one), (54, "Second", child_two)),
        issue_32=json.dumps(
            {
                "number": 32,
                "title": "Spec",
                "body": parent_body,
                "labels": [],
                "state": "OPEN",
            }
        ),
    )
    assert route.decide(root, unlisted_parent).command == route.FEATURE
    view_32 = [call for call in unlisted_parent.calls if call[:3] == ["issue", "view", "32"]]
    assert len(view_32) == 1

    single = FakeGh(issues=issues((32, "Spec", parent_body), (53, "First", child_one)))
    assert route.decide(root, single).command == f"{route.FEATURE} 53"


def test_observe_reads_branch_dirty_and_origin_across_unborn_detached_and_worktree_repos(
    tmp_path: Path,
) -> None:
    unborn = tmp_path / "unborn"
    unborn.mkdir()
    git(unborn, "init", "-q", "-b", "main")
    observed = route.observe(unborn)
    assert observed is not None
    assert observed.branch is None
    assert observed.dirty is False
    assert observed.forge is False

    root = repository(tmp_path / "repo")
    git(root, "checkout", "-q", "--detach", "HEAD")
    detached = route.observe(root)
    assert detached is not None
    assert detached.branch is None
    assert detached.forge is False

    git(root, "remote", "add", "origin", "https://example.invalid/repo.git")
    with_origin = route.observe(root)
    assert with_origin is not None
    assert with_origin.forge is True

    worktree = tmp_path / "wt"
    git(root, "worktree", "add", "-q", "-b", "side", str(worktree), "main")
    wt_obs = route.observe(worktree)
    assert wt_obs is not None
    assert wt_obs.branch == "side"
    assert wt_obs.forge is True
    git(root, "worktree", "remove", "--force", str(worktree))


def test_merged_features_returns_empty_when_packed_refs_has_no_feature_branches(
    tmp_path: Path,
) -> None:
    root = repository(tmp_path / "repo")
    (root / ".git/packed-refs").write_text("# pack-refs with: peeled fully-peeled sorted \n")
    assert route.merged_features(root, "main") == []


def test_fast_mode_skips_hook_probe_and_proposals_and_getattr_rejects_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: Out
) -> None:
    monkeypatch.setattr(hooks_installed, "check", REAL_CHECK)
    root = repository(tmp_path / "repo", ADOPTED)
    assert route.main(["route", "--root", str(root), "--offline", "--json", "--fast"]) == 0
    parsed = json.loads(capsys.readouterr().out)
    assert parsed["stage"] != "hooks"
    assert parsed["also"] == []
    assert "pull request" in route.PULL_REQUEST
    with pytest.raises(AttributeError):
        _ = route.nonexistent_attr_for_test


def test_route_fleet_and_outside_repo_awareness(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    workspace = tmp_path / "ws"
    workspace.mkdir()
    assert route.discover_fleet_repos(tmp_path / "missing") == []
    assert route.discover_fleet_repos(workspace) == []
    assert route.render_fleet_text([]) == "fleet: no git repositories found\n"

    repo_a = repository(
        workspace / "alpha",
        {
            **ADOPTED,
            "docs/process/binding.md": BINDING.replace(
                PIN, f"- Ratchet plugin: 0.0.1 at {'0' * 40}\n"
            ),
            "docs/disputes/0001-x.md": "# 0001: X\n\n- Status: open\n",
            "quality/owed.toml": (
                '[[owed]]\nrule = "other"\npath = "a.md"\nproblem = "p"\nsince = "0.0.1"\n'
            ),
        },
    )
    repo_b = repository(workspace / "beta", {"README.md": "# B\n"})
    (workspace / ".hidden").mkdir()
    assert route.discover_fleet_repos(workspace) == [repo_a, repo_b]
    assert route.discover_fleet_repos(repo_a) == [repo_a]
    assert route.discover_fleet_repos(workspace, [str(repo_b)]) == [repo_b.resolve()]

    assert route.main(["route", "--root", str(workspace), "--offline", "--summary"]) == 0
    ws_out = capsys.readouterr().out
    assert ws_out.startswith("state: branch=none | pr=local |")
    assert "option: found 2 git repo(s)" in ws_out

    assert route.main(["route", "--root", str(workspace), "--offline", "--fleet"]) == 0
    fleet_out = capsys.readouterr().out
    assert "fleet: 2 repository(ies)" in fleet_out
    assert "- alpha [method]" in fleet_out
    assert "- beta [safety]" in fleet_out

    assert (
        route.main(
            ["route", "--root", str(workspace), "--offline", "--repo", str(repo_a), "--json"]
        )
        == 0
    )
    fleet_json = json.loads(capsys.readouterr().out)
    assert len(fleet_json["fleet"]) == 1
    assert fleet_json["fleet"][0]["name"] == "alpha"

    monkeypatch.setattr(route.preflight, "run_gh", lambda *_a, **_kw: None)
    online_fleet = route.fleet_entries([repo_b], offline=False)
    assert online_fleet[0]["mode"] == "safety"


def test_route_summary_header_and_blocked_options(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo_a = repository(
        tmp_path / "alpha",
        {
            **ADOPTED,
            "docs/process/binding.md": BINDING.replace(
                PIN, f"- Ratchet plugin: 0.0.1 at {'0' * 40}\n"
            ),
            "docs/disputes/0001-x.md": "# 0001: X\n\n- Status: open\n",
            "quality/owed.toml": (
                '[[owed]]\nrule = "other"\npath = "a.md"\nproblem = "p"\nsince = "0.0.1"\n'
            ),
        },
    )
    git(repo_a, "remote", "add", "origin", "https://example.invalid/a.git")
    open_gh = FakeGh(pr=json.dumps([{"state": "OPEN", "url": "https://x/1"}]))
    assert route._pr_summary(route.observe(repo_a), open_gh) == "open"  # noqa: SLF001
    assert route._pr_summary(route.observe(repo_a), FakeGh(pr="[]")) == "none"  # noqa: SLF001
    assert route._pr_summary(route.observe(repo_a), FakeGh(pr=None)) == "unavailable"  # noqa: SLF001
    assert route._pr_summary(route.observe(repo_a), None) == "offline"  # noqa: SLF001
    detached = route.Checkout(repo_a, None, "main", dirty=False, forge=True)
    assert route._pr_summary(detached, FakeGh(pr="[]")) == "none"  # noqa: SLF001

    write(repo_a, "dirty.txt", "x\n")
    hdr = route.state_header(repo_a, None)
    assert hdr.dirty is True
    assert hdr.disputes == 1
    assert hdr.owed == 1
    assert hdr.upgrade_available is True
    assert "+upgrade" in route.format_state_header(hdr)
    assert "main*" in route.format_state_header(hdr)

    blocked_step = route.Step("unblock", "blocked", "/ratchet:next", "blocked")
    opts = route.blocked_options(
        repo_a,
        blocked_step,
        route.StateHeader(
            "main",
            dirty=False,
            pr_ci="local",
            disputes=1,
            owed=1,
            upgrade_available=True,
            ready=2,
        ),
    )
    assert any("/ratchet:dispute" in item for item in opts)
    assert any("/ratchet:upgrade" in item for item in opts)
    assert any("/ratchet:fill" in item for item in opts)
    assert any("/ratchet:drain" in item for item in opts)
    assert any("/ratchet:doctor" in item for item in opts)

    adopt_step = route.Step("/ratchet:adopt", "missing", "/ratchet:next", "adopt")
    adopt_opts = route.blocked_options(
        repo_a,
        adopt_step,
        route.StateHeader(
            "main",
            dirty=False,
            pr_ci="local",
            disputes=0,
            owed=0,
            upgrade_available=False,
            ready=0,
        ),
    )
    assert any("/ratchet:audit --fast" in item for item in adopt_opts)
    assert (
        route.blocked_options(
            repo_a,
            route.Step("ok", "ok", "ok", "build"),
            route.StateHeader(
                "main",
                dirty=False,
                pr_ci="local",
                disputes=0,
                owed=0,
                upgrade_available=False,
                ready=1,
            ),
        )
        == []
    )

    assert route.main(["route", "--root", str(repo_a), "--offline", "--summary", "--json"]) == 0
    summary_json = json.loads(capsys.readouterr().out)
    assert summary_json["state"]["disputes"] == 1
    assert "options" in summary_json

    empty_dir = tmp_path / "empty-dir"
    empty_dir.mkdir()
    assert (
        route.blocked_options(
            empty_dir,
            route.Step("/ratchet:init", "not git", "setup", "init"),
            route.StateHeader(
                "none",
                dirty=False,
                pr_ci="local",
                disputes=0,
                owed=0,
                upgrade_available=False,
                ready=0,
            ),
        )
        == []
    )
    single_blocked = route.blocked_options(
        repo_a,
        blocked_step,
        route.StateHeader(
            "main",
            dirty=False,
            pr_ci="local",
            disputes=0,
            owed=0,
            upgrade_available=False,
            ready=1,
        ),
    )
    assert not any("/ratchet:drain" in item for item in single_blocked)
    assert any("/ratchet:doctor" in item for item in single_blocked)
