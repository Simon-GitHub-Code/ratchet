#!/usr/bin/env python3
from __future__ import annotations

import importlib
import json
import sys
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import companions
import gatelib
import plugin_pin

if TYPE_CHECKING:
    from collections.abc import Sequence

    import feature_preflight as preflight
    import formal_model
    import queue_notes

    TRACKER_SETUP: str
    GRILL: str
    SPEC: str
    TICKETS: str
    PULL_REQUEST: str

_ATTR_MODULES = {"preflight": "feature_preflight", "merge_ready": "merge_ready"}
_LAZY_COMPANION_ROLES = {
    "TRACKER_SETUP": "tracker_setup",
    "GRILL": "grill",
    "SPEC": "to_spec",
    "TICKETS": "to_tickets",
}


def __getattr__(name: str) -> object:
    if name in _ATTR_MODULES:
        module = importlib.import_module(_ATTR_MODULES[name])
        globals()[name] = module
        return module
    if name in _LAZY_COMPANION_ROLES:
        return companions.ref(_LAZY_COMPANION_ROLES[name])
    if name == "PULL_REQUEST":
        return pull_request_line()
    raise AttributeError(name)


INSTRUCTION_FILES = ("AGENTS.md", "CLAUDE.md")
ISSUE_LIST_LIMIT = 1000
STANZA = "ratchet:method"
TRACKER_RECORD = Path("docs/agents/issue-tracker.md")
BINDING = Path("docs/process/binding.md")
GLOSSARY = Path("GLOSSARY.md")
GLOSSARY_PLACEHOLDER = "<project>"
DESIGN_BRIEF = Path("docs/design-brief.md")
LOCAL_TICKETS = ".scratch/*/issues/*.md"
LOCAL_SPECS = ".scratch/*/spec.md"
PURPOSE_PLACEHOLDER = "<One paragraph"
PLUGIN_ROOT = Path(__file__).resolve().parents[1]
EXPIRE = (
    "python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode"
    f' "{PLUGIN_ROOT / "scripts/documents.py"}" expire'
)
CHECK_FALLBACK = "the binding's `check` entry point"

INIT = "/ratchet:init"
ADOPT = "/ratchet:adopt"
CONJECTURE = "/ratchet:conjecture"
FEATURE = "/ratchet:feature"


def pull_request_line() -> str:
    res = companions.resolve("pr")
    if res.installed and res.slug is not None:
        return (
            f"open the pull request (`{res.text}` fills the body); its merge job merges it"
            " when the merge judge passes it, and comments why when the merge is yours"
        )
    return (
        "open the pull request with every section of the repository's template filled; its merge"
        " job merges it when the merge judge passes it, and comments why when the merge is yours"
    )


WAIT = "nothing: the merge job merges it once `ci` is green, or comments why the merge is yours"
MERGE_FALLBACK = "the binding's `merge` entry point"
NEXT = "/ratchet:next"
SAFEGUARD = "/ratchet:safeguard"
FILL = "/ratchet:fill"
ARCHITECTURE = "/ratchet:architecture"
ARCHITECTURE_RULE = "architecture"
PRUNE = "/ratchet:prune"
DRAIN = "/ratchet:drain"
DISPUTE = "/ratchet:dispute"
UPGRADE = "/ratchet:upgrade"
STATUS = "/ratchet:status"
DOCTOR = "/ratchet:doctor"
AUDIT = "/ratchet:audit"
BLOCKED_STAGES = frozenset(
    {"blocked", "blocked-run", "owner-merge", "hooks", "fill", "init", "adopt"}
)
EVENTS_LOG = "events.tsv"
EVENTS_HEADER = "date\tevent\tsign\tstatus"
RECORDS_PREFIX = "records/"
DECLINED = "declined"
CHANGES = ".scratch/changes"
BLOCKED_RUN = ": blocked run"
SHOWN = 3


@dataclass(frozen=True)
class Step:
    command: str
    why: str
    then: str
    stage: str


@dataclass(frozen=True)
class Checkout:
    root: Path
    branch: str | None
    default_branch: str
    dirty: bool
    forge: bool = True

    @property
    def on_default(self) -> bool:
        return self.branch in (self.default_branch, None)


def has_origin_remote(root: Path) -> bool:
    git_dir = root / ".git"
    if git_dir.is_dir():
        config = gatelib.read_text(git_dir / "config")
        if (
            config is not None
            and '[remote "origin"]' not in config
            and "include" not in config.lower()
        ):
            return False
    return gatelib.git(root, "remote", "get-url", "origin") is not None


def observe(root: Path) -> Checkout | None:
    status = gatelib.git(root, "status", "--porcelain=v2", "--branch", "--untracked-files=all")
    if status is None:
        return None
    lines = status.splitlines()
    headers = {
        key: value
        for line in lines
        if line.startswith("# ")
        for key, sep, value in (line.removeprefix("# ").partition(" "),)
        if sep
    }
    dirty = any(not line.startswith("# ") for line in lines)
    head = headers.get("branch.head", "")
    branch = (
        None if headers.get("branch.oid") == "(initial)" or head in ("", "(detached)") else head
    )
    default = gatelib.default_branches(root)[0].removeprefix("origin/")
    forge = has_origin_remote(root)
    return Checkout(root, branch, default, dirty, forge)


def review(checkout: Checkout) -> str:
    if checkout.forge:
        return pull_request_line()
    return (
        f"{merge_command(checkout.root, '<branch>')} merges it when the merge judge and `check`"
        f" pass it, and says why when the merge is yours (no forge; {CHANGES}/<branch>.md)"
    )


def names_method(root: Path) -> bool:
    return any(
        STANZA in (root / name).read_text(encoding="utf-8", errors="replace")
        for name in INSTRUCTION_FILES
        if (root / name).is_file()
    )


def check_command(root: Path) -> str:
    command = gatelib.entry_point(root, "check")
    return f"`{command}`" if command else CHECK_FALLBACK


def merge_command(root: Path, branch: str) -> str:
    command = gatelib.entry_point(root, "merge")
    return f"`{command} {branch}`" if command else f"{MERGE_FALLBACK} with `{branch}`"


def records_missing(root: Path) -> str | None:
    glossary = root / GLOSSARY
    if not glossary.is_file():
        return "GLOSSARY.md is missing"
    if GLOSSARY_PLACEHOLDER in glossary.read_text(encoding="utf-8", errors="replace"):
        return f"GLOSSARY.md still holds the `{GLOSSARY_PLACEHOLDER}` placeholder"
    if not (root / DESIGN_BRIEF).is_file():
        return f"{DESIGN_BRIEF} is missing"
    return None


def tracker_tickets(root: Path, gh: preflight.Runner) -> list[preflight.Ticket] | None:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    label = preflight.ready_label(root)
    output = gh(
        [
            "issue",
            "list",
            "--state",
            "open",
            "--label",
            label,
            "--limit",
            str(ISSUE_LIST_LIMIT),
            "--json",
            "number,title,body,labels",
        ]
    )
    if output is None:
        return None
    try:
        data = json.loads(output)
    except ValueError:
        return None
    tickets = []
    for item in data if isinstance(data, list) else []:
        if not isinstance(item, dict) or not isinstance(item.get("number"), int):
            continue
        raw_labels = item.get("labels")
        names = tuple(
            str(entry.get("name", ""))
            for entry in (raw_labels if isinstance(raw_labels, list) else [])
            if isinstance(entry, dict) and entry.get("name")
        )
        tickets.append(
            preflight.Ticket(
                ref=str(item["number"]),
                number=item["number"],
                title=str(item.get("title", "")),
                body=str(item.get("body", "")),
                labels=names or (label,),
                is_open=True,
            )
        )
    return sorted(tickets, key=lambda ticket: ticket.number or 0)


def local_tickets(root: Path, *, ready: bool = True) -> list[preflight.Ticket]:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    label = preflight.ready_label(root)
    tickets = []
    for path in sorted(root.glob(LOCAL_TICKETS)):
        ref = path.relative_to(root).as_posix()
        ticket = preflight.local_ticket(ref, path.read_text(encoding="utf-8", errors="replace"))
        if ticket.is_open and (label in ticket.labels) == ready:
            tickets.append(ticket)
    return tickets


def triage_step(root: Path) -> Step | None:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    waiting = [
        t
        for t in local_tickets(root, ready=False)
        if not preflight.open_blockers(t, root, lambda _args: None)
    ]
    waiting = [t for t in waiting if not any("info" in label for label in t.labels)]
    for_agents = [t for t in waiting if not any("human" in label for label in t.labels)]
    if not waiting:
        return None
    pick = (for_agents or waiting)[0]
    return Step(
        f'agree ticket {pick.ref} "{pick.title}": set its `Status:` to'
        f" {preflight.ready_label(root)} if an agent may build it, or work it yourself",
        f"{len(waiting)} unblocked open ticket(s) wait for triage, and none is agent-ready",
        f"{CONJECTURE} {pick.ref}",
        "triage",
    )


def unsplit_spec(root: Path) -> Step | None:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    for spec in sorted(root.glob(LOCAL_SPECS)):
        if not any((spec.parent / "issues").glob("*.md")):
            ref = spec.relative_to(root).as_posix()
            text = spec.read_text(encoding="utf-8", errors="replace")
            lacking = unstated(preflight.local_ticket(ref, text), root, lambda _args: None)
            if lacking:
                return Step(
                    f"{CONJECTURE} {ref}",
                    f"{ref} has no tickets yet, and the spec {lacking}; its tickets inherit both",
                    f"{companions.ref('to_tickets')} {ref}, then {FEATURE} <ticket>",
                    "specify",
                )
            return Step(
                f"{companions.ref('to_tickets')} {ref}",
                f"{ref} has no tickets yet",
                f"{FEATURE} <ticket>",
                "specify",
            )
    return None


def unstated(ticket: preflight.Ticket, root: Path, gh: preflight.Runner) -> str | None:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    if preflight.conjecture_failure(ticket, root, gh) is not None:
        return "states no conjecture"
    if preflight.operability_failure(ticket, root, gh) is not None:
        return "does not say how it is operated"
    return None


def then_expire(root: Path, ref: str, line: str) -> str:
    import documents  # noqa: PLC0415 # -- lazy import for fast startup

    last = documents.closes(documents.work_tree(root), ref)
    return f"{line}, then run `{EXPIRE}`" if last else line


def expire_step(root: Path) -> Step | None:
    import documents  # noqa: PLC0415 # -- lazy import for fast startup

    left = sorted(documents.listed(documents.work_tree(root)))
    if not left:
        return None
    paths = f"{', '.join(left[:SHOWN])}{' ...' if len(left) > SHOWN else ''}"
    one = len(left) == 1
    return Step(
        EXPIRE,
        f"{paths} {'has' if one else 'have'} expired and {'is' if one else 'are'} still in the"
        f" tree: this deletes {'it' if one else 'them'} and carries {'its' if one else 'their'}"
        " `## Answers` lines to the design brief's `## In the owner's words`",
        NEXT,
        "expire",
    )


def blocking(tickets: list[preflight.Ticket], root: Path, gh: preflight.Runner) -> Step | None:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    for ticket in tickets:
        for ref in ticket.blockers:
            blocker = preflight.fetch(preflight.blocker_ref(ticket, ref, root), root, gh)
            if blocker is not None and blocker.is_open:
                finish = f'finish ticket {blocker.ref} "{blocker.title}", then mark it resolved'
                return Step(
                    finish,
                    f"every agent-ready ticket waits on an open blocker; {ticket.ref} waits on it",
                    NEXT,
                    "blocked",
                )
    return None


def merged_features(root: Path, default_branch: str) -> list[str]:
    if not gatelib.has_refs(root, "refs/heads/feature"):
        return []
    heads = gatelib.git(
        root, "for-each-ref", "--format=%(refname:short) %(objectname)", "refs/heads/feature/"
    )
    if not heads:
        return []
    merges = (
        gatelib.git(root, "rev-list", "--merges", "--first-parent", "--parents", default_branch)
        or ""
    )
    merged = {parent for line in merges.splitlines() for parent in line.split()[2:]}
    pairs = [line.split(" ", 1) for line in heads.splitlines()]
    return [name for name, tip in pairs if tip in merged]


def finished(root: Path, tickets: list[preflight.Ticket], merged: list[str]) -> Step | None:
    for ticket in tickets:
        branch = own_branch(ticket)
        if branch in merged:
            mark = (
                f"mark ticket {ticket.ref} resolved (`Status: resolved` on a local ticket;"
                " close the issue on a forge)"
            )
            return Step(
                then_expire(root, ticket.ref, mark),
                f"branch `{branch}` is merged, yet {ticket.ref} is still open",
                NEXT,
                "resolve",
            )
    return None


def blocked_runs(
    root: Path, default_branch: str, tickets: list[preflight.Ticket] | None = None
) -> dict[str, str]:
    import queue_notes  # noqa: PLC0415 # -- lazy import for fast startup

    if not gatelib.has_refs(root, "refs/stash"):
        return {}
    by_branch = {own_branch(ticket): ticket for ticket in tickets or []}
    listing = gatelib.git(root, "stash", "list", "--format=%gd%x09%gs") or ""
    found: dict[str, str] = {}
    for line in listing.splitlines():
        ref, _, subject = line.partition("\t")
        run = subject.split(": ", 1)[-1]
        branch = run.removesuffix(BLOCKED_RUN)
        if not run.endswith(BLOCKED_RUN):
            continue
        ticket, note = by_branch.get(branch), queue_notes.read_note(root, branch)
        if not of_this_run(root, default_branch, ref, note=note):
            note = {}
        recorded = isinstance(note.get("digest"), str)
        if ticket is not None and recorded and queue_notes.edited(note, ticket):
            continue
        asked = asked_paths(ticket, queue_notes.texts(note.get("causes")), recorded=recorded)
        if not answered(root, default_branch, ref, asked=asked):
            found.setdefault(branch, run)
    return found


def of_this_run(root: Path, default_branch: str, stash: str, *, note: dict[str, object]) -> bool:
    base = note.get("base")
    if not isinstance(base, str):
        return False
    fork = gatelib.git(root, "merge-base", default_branch, stash) or default_branch
    return gatelib.git(root, "merge-base", "--is-ancestor", fork, base) is not None


def asked_paths(ticket: preflight.Ticket | None, causes: list[str], *, recorded: bool) -> list[str]:
    own = [] if ticket is None else [ticket.parent or ""] + ([] if recorded else [ticket.ref])
    return [path for path in [*own, *causes] if path and not path.lstrip("#").isdigit()]


def answered(root: Path, default_branch: str, stash: str, *, asked: list[str]) -> bool:
    if gatelib.git(root, "merge-base", "--is-ancestor", default_branch, stash) is not None:
        return False
    fork = gatelib.git(root, "merge-base", default_branch, stash) or default_branch
    if not asked:
        return False
    return bool(gatelib.git(root, "diff", "--name-only", fork, default_branch, "--", *asked))


def stalled(ticket: preflight.Ticket, runs: dict[str, str]) -> str | None:
    return runs.get(own_branch(ticket))


def own_branch(ticket: preflight.Ticket) -> str:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    return preflight.branch_of(ticket, preflight.slug_of(ticket.title, ticket.number))


def releases(hold: queue_notes.Hold, ticket: preflight.Ticket, default_branch: str) -> list[str]:
    import queue_notes  # noqa: PLC0415 # -- lazy import for fast startup

    ref = ticket.ref
    steps = []
    if queue_notes.SIZE in hold.kinds:
        steps.append(
            f"change the criteria of ticket {ref} so they divide into parts that fit: the"
            " agent's own split of it was refused (the drain's report says why)"
        )
    if queue_notes.QUESTIONS in hold.kinds:
        steps.append(f"answer the open questions the run of {ref} named, on the ticket")
    if queue_notes.GUARD in hold.kinds and hold.based:
        steps.append(f"land the guard edits the run of {ref} named on {default_branch}")
    elif queue_notes.GUARD in hold.kinds:
        steps.append(
            f"change ticket {ref}: its hold was written before the drain kept the commit that"
            f" landing the guard edits on {default_branch} is read from, so landing frees nothing"
        )
    if hold.reviews:
        steps.append(f"run {ARCHITECTURE} for {', '.join(hold.reviews)}")
    meet = meet_step(ref)
    defective = defect_kind(ticket) if hold.owes else None
    if defective in hold.owes:
        others = [kind for kind in hold.owes if kind != defective]
        if others:
            steps.append(f"run {SAFEGUARD} for {', '.join(others)}")
        steps.append(meet)
    elif hold.owes:
        steps.append(f"run {SAFEGUARD} for {', '.join(hold.owes)}")
    return steps or [meet]


def meet_step(ref: str) -> str:
    return f"change ticket {ref} to meet what the drain parked it for"


def owner_merge(default: str, name: str) -> str:
    return f"`git switch {default} && git merge --no-ff {name}`, typed by the owner"


def defect_kind(ticket: preflight.Ticket) -> str | None:
    import application_types  # noqa: PLC0415 # -- lazy import for fast startup

    line = ticket.formal_model
    if line is None or line.defect is None:
        return None
    kinds = application_types.code_kinds(application_types.load().trigger_of(line.defect))
    return kinds[0] if kinds else None


def drain_hold(root: Path, ticket: preflight.Ticket) -> queue_notes.Hold | None:
    import queue_notes  # noqa: PLC0415 # -- lazy import for fast startup

    return queue_notes.held(root, own_branch(ticket), ticket)


def parent_ref_key(ref: str) -> str:
    return ref.lstrip("#")


def without_parents(tickets: list[preflight.Ticket]) -> list[preflight.Ticket]:
    parents = {
        parent_ref_key(t.parent)
        for t in tickets
        if t.parent is not None and parent_ref_key(t.parent) != parent_ref_key(t.ref)
    }
    return [t for t in tickets if parent_ref_key(t.ref) not in parents]


def issue_view_key(number: int) -> tuple[str, ...]:
    return ("issue", "view", str(number), "--json", "number,title,body,labels,state")


def issue_view_payload(ticket: preflight.Ticket) -> str:
    return json.dumps(
        {
            "number": ticket.number,
            "title": ticket.title,
            "body": ticket.body,
            "labels": [{"name": name} for name in ticket.labels],
            "state": "OPEN" if ticket.is_open else "CLOSED",
        }
    )


def cached_runner(gh: preflight.Runner, known: Sequence[preflight.Ticket] = ()) -> preflight.Runner:
    cache: dict[tuple[str, ...], str | None] = {
        issue_view_key(t.number): issue_view_payload(t) for t in known if t.number is not None
    }

    def run(args: Sequence[str]) -> str | None:
        key = tuple(args)
        if key not in cache:
            cache[key] = gh(args)
        return cache[key]

    return run


def fetched_ready(
    root: Path, gh: preflight.Runner | None
) -> tuple[list[preflight.Ticket], bool, preflight.Runner]:
    if gh is None or (listed := tracker_tickets(root, gh)) is None:
        return without_parents(local_tickets(root)), True, (lambda _args: None)
    return without_parents(listed), False, cached_runner(gh, listed)


def agent_ready(root: Path, gh: preflight.Runner | None) -> tuple[list[preflight.Ticket], bool]:
    tickets, local, _runner = fetched_ready(root, gh)
    return tickets, local


def build_step(ready: list[preflight.Ticket], queue: int, checkout: Checkout) -> Step | None:
    if not ready:
        return None
    if queue > 1:
        return Step(
            FEATURE,
            f"{queue} agent-ready tickets state a conjecture: with no ticket named the command"
            " builds them at once, each in a work tree of its own, and merges what the merge judge"
            f" passes; {FEATURE} <ticket> builds one, or ask this session to build one of them"
            " with you here",
            "the drain's one report: what merged, what waits for you and why, every assumption",
            "drain",
        )
    ticket = ready[0]
    return Step(
        f"{FEATURE} {ticket.ref}",
        f'ticket {ticket.ref} "{ticket.title}" is agent-ready with a conjecture;'
        f" or ask this session to build ticket {ticket.ref} with you here",
        review(checkout),
        "build",
    )


def guard_words(kinds: list[str]) -> str:
    import queue_notes  # noqa: PLC0415 # -- lazy import for fast startup

    return (
        ", or ask this session to make the guard edits with you here; their merge is yours"
        if queue_notes.GUARD in kinds
        else ""
    )


def blocked_kinds(root: Path, ticket: preflight.Ticket) -> list[str]:
    import queue_notes  # noqa: PLC0415 # -- lazy import for fast startup

    return queue_notes.texts(queue_notes.read_note(root, own_branch(ticket)).get("holds"))


def _no_ticket_why(gh: preflight.Runner | None, checkout: Checkout, *, local: bool) -> str:
    if gh is not None and local:
        return (
            "the tracker could not be read (`gh` failed) and no local ticket carries"
            " the agent-ready label"
        )
    if gh is None and checkout.forge:
        return (
            f"the tracker was not checked offline (run `{NEXT}` to read it) and no local"
            " ticket carries the agent-ready label"
        )
    return "no open ticket carries the agent-ready label"


def ticket_step(root: Path, gh: preflight.Runner | None, checkout: Checkout) -> Step:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    tickets, local, offline_gh = fetched_ready(root, gh)
    if not tickets:
        return (triage_step(root) or unsplit_spec(root) if local else None) or Step(
            companions.ref("to_spec"),
            _no_ticket_why(gh, checkout, local=local),
            f"{companions.ref('to_tickets')}, then {CONJECTURE} <ticket>",
            "specify",
        )
    done = finished(root, tickets, merged_features(root, checkout.default_branch))
    if done is not None:
        return done
    unblocked = [t for t in tickets if not preflight.open_blockers(t, root, offline_gh)]
    if not unblocked:
        return blocking(tickets, root, offline_gh) or Step(
            companions.ref("to_spec"),
            "every agent-ready ticket names a blocker that cannot be found",
            f"{companions.ref('to_tickets')}, then {CONJECTURE} <ticket>",
            "specify",
        )
    runs = blocked_runs(root, checkout.default_branch, unblocked)
    drained = {t.ref: hold for t in unblocked if (hold := drain_hold(root, t))}

    def free(t: preflight.Ticket) -> bool:
        return not stalled(t, runs) and t.ref not in drained

    stated = [t for t in tickets if free(t) and not unstated(t, root, offline_gh)]
    tickets = [t for t in unblocked if free(t)]
    if not tickets:
        held = unblocked[0]
        if held.ref in drained:
            hold = drained[held.ref]
            why = hold.reasons[0] if hold.reasons else "the drain parked it"
            return Step(
                "; ".join(releases(hold, held, checkout.default_branch)),
                f'the drain parked ticket {held.ref} "{held.title}" and holds it until each part'
                " of the park is met: a change to its text for questions, the guard edits landed"
                f" for guard edits ({why});"
                f" {FEATURE} would be refused again",
                FEATURE + guard_words(hold.kinds),
                "blocked-run",
            )
        return Step(
            f"answer the questions or land the guard edits the blocked run of {held.ref} named"
            f" (stash `{stalled(held, runs)}`) on {checkout.default_branch}; an answer given"
            " elsewhere, as an issue comment, releases it once you drop that stash",
            f"the last {FEATURE} run on every agent-ready ticket blocked, and"
            f" {checkout.default_branch} has not moved since; a rerun would block the same way",
            f"{FEATURE} {held.ref}" + guard_words(blocked_kinds(root, held)),
            "blocked-run",
        )
    first = tickets[0]
    ready = [ticket for ticket in tickets if ticket in stated]
    return build_step(ready, len(stated), checkout) or Step(
        f"{CONJECTURE} {first.ref}",
        f'ticket {first.ref} "{first.title}" is agent-ready but'
        f" {unstated(first, root, offline_gh)}",
        f"{FEATURE} {first.ref}",
        "conjecture",
    )


def switch_step(checkout: Checkout) -> Step | None:
    default, root = checkout.default_branch, checkout.root
    if gatelib.git(root, "merge-base", "--is-ancestor", "HEAD", default) is None:
        return None
    if (
        checkout.forge
        and gatelib.git(root, "merge-base", "--is-ancestor", default, "HEAD") is not None
    ):
        return None
    return Step(
        f"git switch {default}",
        f"`{default}` holds every commit of branch `{checkout.branch}`, so it has nothing to merge",
        NEXT,
        "switch",
    )


def _open_pull_request(output: str | None) -> tuple[bool, str | None]:
    if output is None:
        return False, None
    try:
        data: object = json.loads(output)
    except ValueError:
        return False, None
    if isinstance(data, dict):
        return True, str(data.get("url", "")) if data.get("state") == "OPEN" else None
    if isinstance(data, list):
        opened = next(
            (
                str(item.get("url", ""))
                for item in data
                if isinstance(item, dict) and item.get("state", "OPEN") == "OPEN"
            ),
            None,
        )
        return True, opened
    return False, None


def pull_request_step(checkout: Checkout, gh: preflight.Runner | None) -> Step:
    if not checkout.forge:
        return Step(
            merge_command(checkout.root, checkout.branch or ""),
            f"branch `{checkout.branch}` is clean and there is no forge: the entry point merges"
            " it when the merge judge and `check` pass it, and prints why when the merge is"
            f" yours (then: `git switch {checkout.default_branch} && git merge --no-ff"
            f" {checkout.branch}`); its change description"
            f" is {CHANGES}/{checkout.branch.replace('/', '-') if checkout.branch else ''}.md",
            NEXT,
            "merge",
        )
    if gh is None:
        return Step(
            pull_request_line(),
            f"branch `{checkout.branch}` is clean; the forge was not checked offline, so run"
            f" `{NEXT}` to see whether a pull request is already open",
            WAIT,
            "pull-request",
        )
    output = gh(
        ["pr", "list", "--head", checkout.branch or "", "--state", "open", "--json", "state,url"]
    )
    checked, url = _open_pull_request(output)
    if url is not None:
        return Step(WAIT, f"pull request {url} is open", FEATURE + " <ticket>", "review")
    why = (
        f"branch `{checkout.branch}` is clean and has no open pull request"
        if checked
        else f"branch `{checkout.branch}` is clean, and the forge could not be read (`gh` failed);"
        " check whether a pull request is already open"
    )
    return Step(pull_request_line(), why, WAIT, "pull-request")


def adoption_step(root: Path) -> Step | None:
    binding = root / BINDING
    if not binding.is_file():
        return Step(
            ADOPT,
            f"{BINDING} is missing, so no gate is bound",
            companions.ref("grill"),
            "adopt",
        )
    if plugin_pin.pinned(binding.read_text(errors="replace")) is None:
        return Step(
            ADOPT,
            f"{BINDING} has no plugin pin, so an adoption stopped before it bound the gates;"
            " it resumes from the templates already copied, on its own branch if it has one",
            companions.ref("grill"),
            "adopt",
        )
    return None


def setup_step(root: Path, *, check_hooks: bool = True) -> Step | None:
    tracker_cmd = companions.ref("tracker_setup")
    if not names_method(root):
        return Step(INIT, "AGENTS.md does not name the method", tracker_cmd, "init")
    agents = root / "AGENTS.md"
    if agents.is_file() and PURPOSE_PLACEHOLDER in agents.read_text(errors="replace"):
        return Step(
            INIT,
            "AGENTS.md still holds the purpose placeholder, so init did not finish",
            tracker_cmd,
            "init",
        )
    if not (root / TRACKER_RECORD).is_file():
        return Step(
            tracker_cmd,
            f"{TRACKER_RECORD} is missing: no tracker, no labels (the setup is the owner's)",
            ADOPT,
            "tracker",
        )
    if adoption := adoption_step(root):
        return adoption
    if not check_hooks:
        return None
    import hooks_installed  # noqa: PLC0415 # -- lazy import for fast startup

    hooks = hooks_installed.check(root)
    return None if hooks is None else Step(hooks.fix, hooks.detail, NEXT, "hooks")


def dirty_step(checkout: Checkout) -> Step:
    root, default = checkout.root, checkout.default_branch
    if not checkout.on_default:
        return Step(
            f"run {check_command(root)}, then commit on branch `{checkout.branch}`",
            "the working tree has uncommitted changes",
            review(checkout),
            "change",
        )
    import merge_ready  # noqa: PLC0415 # -- lazy import for fast startup

    paths = merge_ready.uncommitted(root)
    named = checkout.branch == default
    if named and paths and not merge_ready.not_records(root, merge_ready.default_ref(root), paths):
        more = len(paths) - SHOWN
        listed = ", ".join(paths[:SHOWN]) + (f" and {more} more" if more > 0 else "")
        if checkout.forge:
            return Step(
                f"commit them on a branch of their own, then {pull_request_line()}",
                f"the work tree of `{default}` holds records alone ({listed}); the merge judge"
                " asks no verdict record of them",
                WAIT,
                "records",
            )
        return Step(
            merge_command(root, "--records"),
            f"the work tree of `{default}` holds records alone ({listed}): an agent runs this; it"
            " commits them on a branch of their own and merges it when the merge judge and"
            " `check` pass it",
            NEXT,
            "records",
        )
    return Step(
        f"run {check_command(root)}, then commit on a branch of its own, never on `{default}`",
        f"the work tree of `{default}` has uncommitted changes",
        review(checkout),
        "change",
    )


def records_stopped(checkout: Checkout) -> Step | None:
    if checkout.forge or not (checkout.branch or "").startswith(RECORDS_PREFIX):
        return None
    again = merge_command(checkout.root, "--records")
    return Step(
        again,
        f"a run of {again} stopped on branch `{checkout.branch}` before it switched back to"
        f" `{checkout.default_branch}`: an agent runs it again, and it picks up where that run"
        " stopped",
        NEXT,
        "records",
    )


def owned_by_a_run(root: Path, name: str) -> bool:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup
    import queue_notes  # noqa: PLC0415 # -- lazy import for fast startup

    return name.startswith(preflight.FEATURE_BRANCHES) or bool(queue_notes.read_note(root, name))


def could_be_records(root: Path, default: str, name: str) -> bool:
    import merge_ready  # noqa: PLC0415 # -- lazy import for fast startup

    listed = gatelib.git(root, "diff", "--name-only", "--no-renames", f"{default}...{name}")
    paths = (listed or "").split("\n")
    paths = [path for path in paths if path]
    shapes = [kind.shape for kind in merge_ready.RECORDS]
    return bool(paths) and all(any(shape.fullmatch(path) for shape in shapes) for path in paths)


def first_commit_time(root: Path, default: str, name: str) -> int:
    said = gatelib.git(root, "log", "--reverse", "--format=%at", f"{default}..{name}")
    log = (said or "").split()
    return int(log[0]) if log else 0


def checked_out(root: Path) -> set[str]:
    listed = gatelib.git(root, "worktree", "list", "--porcelain") or ""
    return {
        line.removeprefix("branch refs/heads/")
        for line in listed.splitlines()
        if line.startswith("branch refs/heads/")
    }


def unowned_branches(checkout: Checkout) -> list[str]:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    root, default = checkout.root, checkout.default_branch
    if not gatelib.has_other_local_branches(
        root, default, checkout.branch, ignore_prefixes=preflight.FEATURE_BRANCHES
    ):
        return []
    listed = gatelib.git(root, "branch", "--no-merged", default, "--format=%(refname:short)")
    candidates = [name for name in (listed or "").split() if name not in (default, checkout.branch)]
    if not candidates:
        return []
    held = (
        set()
        if (root / ".git").is_dir() and not (root / ".git/worktrees").is_dir()
        else checked_out(root)
    )
    names = [name for name in candidates if name not in held and not owned_by_a_run(root, name)]
    return (
        sorted(names, key=lambda name: first_commit_time(root, default, name))
        if len(names) > 1
        else names
    )


def waiting_records(checkout: Checkout) -> list[str]:
    import merge  # noqa: PLC0415 # -- lazy import for fast startup

    root, default = checkout.root, checkout.default_branch
    return [
        name
        for name in unowned_branches(checkout)
        if could_be_records(root, default, name) and merge.holds_only_records(root, default, name)
    ]


def described(root: Path, default: str, name: str) -> bool:
    listed = gatelib.git(root, "diff", "--name-only", "--no-renames", f"{default}...{name}")
    return f"{CHANGES}/{name.replace('/', '-')}.md" in (listed or "").split("\n")


def owner_branch_waiting(checkout: Checkout) -> Step | None:
    import formal_model  # noqa: PLC0415 # -- lazy import for fast startup
    import merge  # noqa: PLC0415 # -- lazy import for fast startup
    import merge_ready  # noqa: PLC0415 # -- lazy import for fast startup

    root, default = checkout.root, checkout.default_branch
    for name in unowned_branches(checkout):
        if name.startswith(f"{formal_model.NAMESPACE}/") or not described(root, default, name):
            continue
        reasons = merge_ready.judge(root, f"{merge.HEADS}{default}", f"{merge.HEADS}{name}")
        if reasons:
            return Step(
                owner_merge(default, name),
                f"the merge judge leaves branch `{name}` to the owner, and no run is attached to"
                f" it: {reasons[0].text}; {merge_command(root, name)} prints every reason. A ticket"
                " held for the change it carries is released once it lands",
                NEXT,
                "owner-merge",
            )
    return None


def records_waiting(checkout: Checkout) -> Step | None:
    import merge  # noqa: PLC0415 # -- lazy import for fast startup
    import merge_ready  # noqa: PLC0415 # -- lazy import for fast startup

    root, default = checkout.root, checkout.default_branch
    waiting = waiting_records(checkout)
    if not waiting:
        return None
    name = waiting[0]
    count = len(waiting)
    more = f"; {count} such branches wait, and this is the oldest" if count > 1 else ""
    reasons = merge_ready.judge(root, f"{merge.HEADS}{default}", f"{merge.HEADS}{name}")
    if not reasons:
        return Step(
            merge_command(root, name),
            f"branch `{name}` holds records and was not merged; its change holds only records,"
            " and the merge judge passes them, so an agent runs this, and it merges them when"
            f" `check` is green on the merge result{more}",
            NEXT,
            "records",
        )
    return Step(
        owner_merge(default, name),
        f"the merge judge leaves branch `{name}` to the owner, and its change holds only"
        f" records, so the owner merges or deletes it: {reasons[0].text};"
        f" {merge_command(root, name)} prints every reason{more}",
        NEXT,
        "records",
    )


def decide(root: Path, gh: preflight.Runner | None, *, fast: bool = False) -> Step:
    with gatelib.cached_git(), gatelib.cached_listings():
        return _decide(root, gh, fast=fast)


def _decide(root: Path, gh: preflight.Runner | None, *, fast: bool = False) -> Step:
    checkout = observe(root)
    if checkout is None:
        return Step(
            INIT, f"{root} is not a git repository", companions.ref("tracker_setup"), "init"
        )
    first = setup_step(root, check_hooks=not fast) or records_stopped(checkout)
    if first is not None:
        return first
    if checkout.dirty:
        return dirty_step(checkout)
    if not checkout.on_default:
        return switch_step(checkout) or pull_request_step(checkout, gh)
    waiting = records_waiting(checkout) or owner_branch_waiting(checkout) or fill_step(root)
    if waiting is not None:
        return waiting
    missing = records_missing(root)
    step = expire_step(root) or (
        Step(
            companions.ref("grill"),
            missing,
            f"{companions.ref('to_spec')}, then {companions.ref('to_tickets')}",
            "records",
        )
        if missing
        else ticket_step(root, gh, checkout)
    )
    formal = upkeep(root, gh, checkout)
    work = prune_step(root, step, checkout.default_branch) or step
    return (
        review_step(root, work, formal.defects)
        or safeguard_step(root, work, formal.defects)
        or architecture_step(root, work)
        or formal_step(formal, checkout, work)
        or work
    )


def fill_step(root: Path) -> Step | None:
    import owed  # noqa: PLC0415 # -- lazy import for fast startup

    owing = owed.fill_first(root)
    if not owing:
        return None
    rules = ", ".join(sorted({entry.rule for entry in owing}))
    return Step(
        FILL,
        f"the upgrade to {owing[0].since} left {len(owing)} rows owed ({rules}) that an agent"
        " writes from the repository alone: it reads the tree and its tools, proposes each row"
        " and writes it, and nothing asks you. No feature or drain starts until they are written",
        NEXT,
        "fill",
    )


def review_step(root: Path, instead: Step, defects: frozenset[str]) -> Step | None:
    import application_types  # noqa: PLC0415 # -- lazy import for fast startup
    import triggers  # noqa: PLC0415 # -- lazy import for fast startup

    owing = triggers.reviews_owed(root)
    if not owing:
        return None
    reopening = application_types.load().architecture
    said = []
    for review in owing:
        if application_types.code_kinds(review.trigger):
            count = review.count
            said.append(
                f"`{review.name}` has arrived ({count} instance{'s' * (count != 1)}) and reopens"
                f" the architecture: {reopening[review.trigger]}"
            )
        else:
            said.append(
                f"the declared life event `{review.name}` reopens the architecture:"
                f" {reopening[review.trigger]}"
            )
    code = any(application_types.code_kinds(review.trigger) for review in owing)
    cost = (
        "the change that brought the kind was free, one that adds another waits for this"
        if code
        else "a declared event is never red"
    )
    then = (
        safeguard_step(root, instead, defects) or architecture_step(root, instead) or instead
    ).command
    return Step(
        ARCHITECTURE,
        f"{'; '.join(said)}. Or carry on with {instead.command}: {cost}",
        then,
        "architecture-review",
    )


def safeguard_step(root: Path, instead: Step, defects: frozenset[str]) -> Step | None:
    import application_types  # noqa: PLC0415 # -- lazy import for fast startup
    import triggers  # noqa: PLC0415 # -- lazy import for fast startup

    owing = [row for row in triggers.owed(root) if row.question not in defects]
    if not owing:
        return None
    arrived: dict[str, list[triggers.Owed]] = {}
    for row in owing:
        arrived.setdefault(row.trigger, []).append(row)
    said = []
    for trigger, rows in arrived.items():
        questions_owed = ", ".join(row.question for row in rows)
        if application_types.code_kinds(trigger):
            count = rows[0].count
            said.append(
                f"`{rows[0].name}` has arrived ({count} instance{'s' * (count != 1)})"
                f" and owes {questions_owed}"
            )
        else:
            said.append(f"the declared life event `{rows[0].name}` owes {questions_owed}")
    code = any(application_types.code_kinds(row.trigger) for row in owing)
    cost = (
        "the change that brought the kind was free, one that adds another waits for this"
        if code
        else "a declared event is never red"
    )
    then = (architecture_step(root, instead) or instead).command
    return Step(
        SAFEGUARD,
        f"{'; '.join(said)}. Or carry on with {instead.command}: {cost}",
        then,
        "safeguard",
    )


@dataclass(frozen=True)
class Upkeep:
    defects: frozenset[str] = frozenset()
    ticket: preflight.Ticket | None = None
    stated: bool = True
    waiting: str | None = None
    behind: formal_model.Behind | None = None


def formal_tickets(root: Path, gh: preflight.Runner | None) -> list[preflight.Ticket]:
    ready, local = agent_ready(root, gh)
    unready = local_tickets(root, ready=False) if local else []
    return [ticket for ticket in [*ready, *unready] if ticket.formal_model is not None]


def upkeep(root: Path, gh: preflight.Runner | None, checkout: Checkout) -> Upkeep:
    import formal_model  # noqa: PLC0415 # -- lazy import for fast startup

    formal = formal_model.read(gatelib.read_text(root / BINDING) or "")
    if formal is None and not formal_model.started(root):
        return Upkeep()
    lines = [(ticket, ticket.formal_model) for ticket in formal_tickets(root, gh)]
    defects = frozenset(line.defect for _, line in lines if line and line.defect)
    for ticket, line in lines:
        if line and line.round:
            stated = unstated(ticket, root, gh or (lambda _args: None)) is None
            return Upkeep(defects, ticket=ticket, stated=stated)
    branch = formal_model.waiting(root, checkout.default_branch)
    if branch is not None or formal is None:
        return Upkeep(defects, waiting=branch)
    return Upkeep(defects, behind=formal_model.behind(root, checkout.default_branch, formal))


def formal_step(upkeeping: Upkeep, checkout: Checkout, instead: Step) -> Step | None:
    carry = f"Or carry on with {instead.command}: nothing is red for it"
    if upkeeping.ticket is not None:
        ticket = upkeeping.ticket
        if not upkeeping.stated:
            return None
        return Step(
            f"{FEATURE} {ticket.ref}",
            f'ticket {ticket.ref} "{ticket.title}" carries what the formal model\'s last round'
            f" found, and fixing it is the model's next step. {carry}",
            instead.command,
            "formal-ticket",
        )
    if upkeeping.waiting is not None:
        return Step(
            owner_merge(checkout.default_branch, upkeeping.waiting),
            f"branch `{upkeeping.waiting}` holds a round of the formal model's upkeep, and it"
            f" changes guard paths, so it waits for your merge. {carry}",
            instead.command,
            "formal-round",
        )
    late = upkeeping.behind
    if late is None:
        return None
    if not late.synced:
        why = (
            "the formal model has never been checked against the code: the binding's"
            " `- Synced:` line names no commit"
        )
    elif not late.commit:
        why = (
            f"the formal model may be behind: this clone does not hold the `- Synced:` commit"
            f" {late.synced}, so it cannot tell; fetch the default branch's full history, then"
            " run this again"
        )
    else:
        why = (
            f"the formal model is behind the code it mirrors: commit {late.commit} on"
            f" `{checkout.default_branch}` changed mirrored code after the `- Synced:` commit"
            f" {late.synced}, so a round checks the model against it"
        )
    return Step(SAFEGUARD, f"{why}. {carry}", instead.command, "formal-upkeep")


def architecture_step(root: Path, instead: Step) -> Step | None:
    import owed  # noqa: PLC0415 # -- lazy import for fast startup

    owing = [entry for entry in owed.read(root).entries if entry.rule == ARCHITECTURE_RULE]
    if not owing:
        return None
    return Step(
        ARCHITECTURE,
        f"the architecture is owed since the upgrade to {owing[0].since}: no decision record"
        " says how the system is built, what was weighed against it and what changing it would"
        " cost, or the binding declares no parts; an agent drafts the options from the code and"
        f" asks you once. Or carry on with {instead.command}: nothing is red for it",
        instead.command,
        "architecture",
    )


def prune_step(root: Path, instead: Step, default_branch: str) -> Step | None:
    import documents  # noqa: PLC0415 # -- lazy import for fast startup
    import owed  # noqa: PLC0415 # -- lazy import for fast startup

    owing = owed.comments(root)
    if owing:
        return Step(
            f"{PRUNE} comments",
            f"{len(owing)} comment(s) are owed in quality/owed.toml, and a batch deletes or"
            " encodes as many as the change-size ceiling allows. Or carry on with"
            f" {instead.command}: nothing is red for it",
            instead.command,
            "prune",
        )
    pass_due = documents.due(root, default_branch)
    if pass_due is None:
        return None
    return Step(
        f"{PRUNE} pages",
        f"{pass_due.merges} merges have landed since the last prune pass, and {pass_due.page}"
        f" cites `{pass_due.path}`, which changed after it: a pass cuts what the code now says."
        f" Or carry on with {instead.command}: nothing is red for it",
        instead.command,
        "prune",
    )


def declined_signs(root: Path) -> set[tuple[str, str]]:
    import drift  # noqa: PLC0415 # -- lazy import for fast startup

    return {(c[1], c[2]) for c in drift.read_events(root)}


def event_proposals(root: Path) -> list[str]:
    import application_types  # noqa: PLC0415 # -- lazy import for fast startup

    declined = declined_signs(root)
    events = application_types.load().events
    lines = []
    for name, signs in application_types.signs_seen(root).items():
        fresh = [path for sign, path in signs.items() if (name, sign) not in declined]
        if fresh:
            lines.append(
                f"`{fresh[0]}` is a sign that the project is `{name}` ({events[name].meaning}):"
                f" if it is, type `{SAFEGUARD} {name}`; if not yet, say so and it is not proposed"
                " again until a new sign of it appears"
            )
    return lines


def decline(root: Path, event: str) -> int:
    import application_types  # noqa: PLC0415 # -- lazy import for fast startup
    import drift  # noqa: PLC0415 # -- lazy import for fast startup
    import questions  # noqa: PLC0415 # -- lazy import for fast startup

    if event == drift.EVENT:
        return drift.decline(root, today=questions.today())
    signs = application_types.signs_seen(root).get(event, {})
    if not signs:
        print(f"route: no sign of `{event}` is proposed, so there is nothing to decline")
        return 2
    drift.append_events(
        root,
        (f"{questions.today()}\t{event}\t{sign}\t{DECLINED}" for sign in signs),
    )
    print(f"route: `{event}` is not proposed again until a new sign of it appears")
    return 0


def pin_proposals(root: Path, plugin: Path = PLUGIN_ROOT) -> list[str]:
    pin = plugin_pin.pinned(gatelib.read_text(root / BINDING))
    if pin is None or plugin_pin.relation(pin, plugin) is not plugin_pin.Relation.NEWER:
        return []
    return [
        (
            f"the Ratchet plugin in use is {plugin_pin.version_of(plugin)}, newer than the"
            f" {pin.version} the binding pins: run `{plugin_pin.upgrade_command(plugin)}`, which"
            " moves the pin, the workflow refs and the permission rules together"
        )
    ]


def expired_switches(root: Path) -> list[str]:
    import datetime as dt  # noqa: PLC0415 # -- lazy import for fast startup

    import flags  # noqa: PLC0415 # -- lazy import for fast startup

    text = gatelib.read_text(root / flags.REGISTRY)
    if text is None:
        return []
    return flags.expired(flags.parse(text)[0], dt.datetime.now(tz=dt.UTC).date())


def loop_wait_proposal(root: Path, records: list[dict[str, object]]) -> list[str]:
    import statistics  # noqa: PLC0415 # -- lazy import for fast startup

    import justfile_text  # noqa: PLC0415 # -- lazy import for fast startup
    import loop_budget  # noqa: PLC0415 # -- lazy import for fast startup
    import runrecord  # noqa: PLC0415 # -- lazy import for fast startup

    has_state = (root / gatelib.THRESHOLDS).is_file() or (root / runrecord.TIMING).is_file()
    if adoption_step(root) is not None or not has_state or loop_budget.budget_of(root) is not None:
        return []
    justfile = gatelib.read_text(root / "justfile") or ""
    tier1 = frozenset(justfile_text.listed(justfile, "tier1_gates"))
    times = loop_budget.check_run_times(records, tier1_gates=tier1)
    question = (
        '`loop.wait`: "When you ask for a check on a small change, how long will you wait'
        ' for the answer?"'
    )
    tail = (
        "a number under the median makes every check red until the loop is narrowed;"
        " write the answer as `[ceilings.loop]` `seconds` in `quality/thresholds.toml` on a branch"
    )
    if not times:
        return [f"{question} (no check runs are recorded yet; {tail})"]
    low, high, med = min(times), max(times), statistics.median(times)
    unit = "run" if len(times) == 1 else "runs"
    return [
        (
            f"{question} (the last {len(times)} check {unit} took {low:.1f}s to {high:.1f}s,"
            f" median {med:.1f}s; {tail})"
        )
    ]


def last_unread_detail(records: list[dict[str, object]]) -> str:
    import runrecord  # noqa: PLC0415 # -- lazy import for fast startup

    last = next(
        (
            rec
            for rec in reversed(records)
            if rec.get("kind") == runrecord.TIER and "judgement" in rec
        ),
        {},
    )
    missing = last.get("missing") or last.get("detail")
    return missing if isinstance(missing, str) and missing else ""


def not_judged_proposals(records: list[dict[str, object]]) -> list[str]:
    import loop_budget  # noqa: PLC0415 # -- lazy import for fast startup
    import questions  # noqa: PLC0415 # -- lazy import for fast startup

    found = loop_budget.trailing_not_judged(records)
    if found is None or found[1] < questions.STREAK:
        return []
    reason, count = found
    if reason is loop_budget.Reason.MACHINE:
        return [
            (
                f"the loop budget was not judged {count} runs in a row because {reason.value}"
                " (for the owner: run `check` on a quieter machine or cap parallel gates with"
                " `RATCHET_JOBS`)"
            )
        ]
    if reason is loop_budget.Reason.UNREAD:
        detail = (
            last_unread_detail(records)
            or "the `loop` job needs `actions: read` to read the run's jobs and timing artefacts"
        )
        return [
            f"the loop budget was not judged {count} runs in a row because {reason.value}: {detail}"
        ]
    return []


def tier2_time_proposal(key: str, rec: dict[str, object]) -> str | None:
    import loop_budget  # noqa: PLC0415 # -- lazy import for fast startup
    import machine  # noqa: PLC0415 # -- lazy import for fast startup

    if rec.get("status") != "red":
        return None
    seconds = loop_budget.finite_seconds(rec.get("seconds"))
    ceiling = loop_budget.finite_seconds(rec.get("ceiling"))
    if seconds is None or ceiling is None or seconds <= ceiling:
        return None
    m_raw = loop_budget.finite_seconds(rec.get("m"))
    read_ok = rec.get("machine_read") is True
    m_val = 1.0 if m_raw is None else m_raw
    explained = loop_budget.explained_seconds(loop_budget.Reading(seconds, m_val, read_ok))
    if read_ok and m_val >= machine.NOISE_FLOOR and seconds - explained <= ceiling:
        return None
    if not read_ok:
        note = "the machine could not be read, so a busy machine is a possible cause"
    elif explained > 0:
        note = f"the machine explains {explained:.1f}s of it"
    else:
        note = "the machine explains none of it"
    return (
        f"tier 2 is red on time alone: `{key}` took {seconds:.1f}s of {ceiling:g}s;"
        f" {note}; every gate passed; way out: narrow the gate to what the change"
        " reaches (## What each gate reads), make it less work, or raising the ceiling"
        " is an owner's record"
    )


def tier2_time_proposals(root: Path, records: list[dict[str, object]]) -> list[str]:
    import justfile_text  # noqa: PLC0415 # -- lazy import for fast startup
    import runrecord  # noqa: PLC0415 # -- lazy import for fast startup

    justfile = gatelib.read_text(root / "justfile") or ""
    tier2 = frozenset(justfile_text.listed(justfile, "tier2_gates"))

    def is_tier2(rec: dict[str, object]) -> bool:
        return "kind" not in rec and (
            rec.get("tier") == "tier2" or rec.get("key") in tier2 or rec.get("key") == "tier2"
        )

    tier2_records = [rec for rec in records if is_tier2(rec)]
    if not tier2_records:
        return []
    last_run = tier2_records[-1].get("run")
    if isinstance(last_run, str) and last_run and last_run != runrecord.NO_RUN:
        scope = [rec for rec in records if "kind" not in rec and rec.get("run") == last_run]
    else:
        scope = tier2_records
    latest = {key: rec for rec in scope if isinstance(key := rec.get("key"), str)}
    if any(rec.get("exit") != 0 or isinstance(rec.get("exit"), bool) for rec in latest.values()):
        return []
    return [
        proposal
        for key, rec in latest.items()
        if is_tier2(rec) and (proposal := tier2_time_proposal(key, rec)) is not None
    ]


def ceiling_proposals(root: Path) -> list[str]:
    import budget  # noqa: PLC0415 # -- lazy import for fast startup
    import runrecord  # noqa: PLC0415 # -- lazy import for fast startup

    text = gatelib.read_text(root / gatelib.THRESHOLDS)
    if not text:
        return []
    return [
        (
            f"`ceilings.seconds.{key}` is {current:g}s and can be lowered to {proposed:g}s"
            f" (from {count} green runs: run `just budget {key} --set` to tighten it)"
        )
        for key, current, proposed, count in budget.lowering_offers(text, root / runrecord.TIMING)
    ]


def loop_proposals(root: Path) -> list[str]:
    import runrecord  # noqa: PLC0415 # -- lazy import for fast startup

    records = list(runrecord.read(root / runrecord.TIMING))
    return (
        loop_wait_proposal(root, records)
        + not_judged_proposals(records)
        + tier2_time_proposals(root, records)
    )


def slow_bite_proposals(root: Path) -> list[str]:
    import project_bite  # noqa: PLC0415 # -- lazy import for fast startup

    return [
        (
            f"`{project_bite.REGISTRY}` gate `{slow.gate}` bite `{slow.bite}` ran in"
            f" {slow.seconds:.1f}s with no `args` (over the `tier0` ceiling of"
            f" {slow.ceiling:g}s). Narrow it with `args` in `{project_bite.REGISTRY}`,"
            ' or record `whole = "<reason>"` if it cannot be narrowed'
        )
        for slow in project_bite.recorded_slow_bites(root)
    ]


def _all_proposals(root: Path) -> list[str]:
    import drift  # noqa: PLC0415 # -- lazy import for fast startup
    import questions  # noqa: PLC0415 # -- lazy import for fast startup
    import runrecord  # noqa: PLC0415 # -- lazy import for fast startup
    import tier2_projection  # noqa: PLC0415 # -- lazy import for fast startup

    with runrecord.read_once():
        return (
            pin_proposals(root)
            + questions.proposals(root)
            + event_proposals(root)
            + expired_switches(root)
            + loop_proposals(root)
            + ceiling_proposals(root)
            + slow_bite_proposals(root)
            + tier2_projection.proposals(root)
            + drift.proposals(root)
        )


@dataclass(frozen=True, slots=True)
class StateHeader:
    branch: str
    dirty: bool
    pr_ci: str
    disputes: int
    owed: int
    upgrade_available: bool
    ready: int


def _pr_summary(checkout: Checkout | None, gh: preflight.Runner | None) -> str:
    if checkout is None or not checkout.forge:
        return "local"
    if gh is None:
        return "offline"
    if not checkout.branch:
        return "none"
    checked, url = _open_pull_request(
        gh(["pr", "list", "--head", checkout.branch, "--state", "open", "--json", "state,url"])
    )
    if url is not None:
        return "open"
    return "none" if checked else "unavailable"


def state_header(
    root: Path,
    gh: preflight.Runner | None,
    *,
    plugin: Path = PLUGIN_ROOT,
) -> StateHeader:
    import dispute  # noqa: PLC0415 # -- lazy import for fast startup
    import owed  # noqa: PLC0415 # -- lazy import for fast startup

    checkout = observe(root)
    if checkout is None:
        branch = "none"
        dirty = False
    else:
        branch = checkout.branch or "(detached)"
        dirty = checkout.dirty
    open_disputes = len(dispute.list_disputes(root, status="open"))
    owed_count = len(owed.read(root).entries)
    upgrade_available = bool(pin_proposals(root, plugin))
    ready_count = len(agent_ready(root, gh)[0])
    return StateHeader(
        branch=branch,
        dirty=dirty,
        pr_ci=_pr_summary(checkout, gh),
        disputes=open_disputes,
        owed=owed_count,
        upgrade_available=upgrade_available,
        ready=ready_count,
    )


def format_state_header(header: StateHeader) -> str:
    branch_tag = f"{header.branch}*" if header.dirty else header.branch
    owed_tag = f"{header.owed}+upgrade" if header.upgrade_available else str(header.owed)
    return (
        f"state: branch={branch_tag} | pr={header.pr_ci} | disputes={header.disputes}"
        f" | owed={owed_tag} | ready={header.ready}"
    )


def discover_fleet_repos(root: Path, repos: Sequence[str] = ()) -> list[Path]:
    if repos:
        return [Path(item).expanduser().resolve() for item in repos]
    if not root.is_dir():
        return []
    children = [
        child
        for child in sorted(root.iterdir())
        if child.is_dir() and not child.name.startswith(".") and (child / ".git").exists()
    ]
    if children:
        return children
    return [root] if (root / ".git").exists() else []


def blocked_options(root: Path, step: Step, header: StateHeader) -> list[str]:
    if step.stage not in BLOCKED_STAGES:
        return []
    options: list[str] = []
    if step.stage == "init" and header.branch == "none":
        repos = discover_fleet_repos(root)
        if repos:
            options.append(
                f"found {len(repos)} git repo(s) under {root}; run `{NEXT} --fleet` to inspect them"
            )
    if header.disputes:
        options.append(f"resolve {header.disputes} open dispute(s) with `{DISPUTE}`")
    if header.upgrade_available:
        options.append(f"upgrade the pinned Ratchet plugin with `{UPGRADE}`")
    if header.owed and step.stage != "fill":
        options.append(f"settle {header.owed} owed row(s) with `{FILL}`")
    if step.stage in ("blocked", "blocked-run"):
        if header.ready > 1:
            options.append(f"drain independent ready tickets with `{DRAIN}`")
        options.append(f"check runtime health with `{DOCTOR}` or `{STATUS}`")
    elif step.stage in ("owner-merge", "hooks", "fill", "adopt"):
        options.append(f"inspect repo health with `{STATUS}` or `{AUDIT} --fast`")
    return options


def fleet_entries(
    repos: Sequence[Path],
    *,
    offline: bool,
    plugin: Path = PLUGIN_ROOT,
) -> list[dict[str, object]]:
    import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

    entries: list[dict[str, object]] = []
    for repo in repos:
        gh: preflight.Runner | None = (
            None if offline else (lambda args, cwd=repo: preflight.run_gh(args, cwd=cwd))
        )
        step = decide(repo, gh)
        header = state_header(repo, gh, plugin=plugin)
        mode = "method" if names_method(repo) and (repo / BINDING).is_file() else "safety"
        entries.append(
            {
                "root": str(repo),
                "name": repo.name,
                "mode": mode,
                "state": asdict(header),
                **asdict(step),
            }
        )
    return entries


def render_fleet_text(entries: Sequence[dict[str, object]]) -> str:
    if not entries:
        return "fleet: no git repositories found\n"
    lines = [f"fleet: {len(entries)} repository(ies)"]
    for entry in entries:
        state = entry["state"]
        branch = state["branch"] if isinstance(state, dict) else "none"
        disputes = state["disputes"] if isinstance(state, dict) else 0
        owed_count = state["owed"] if isinstance(state, dict) else 0
        ready = state["ready"] if isinstance(state, dict) else 0
        lines.append(
            f"- {entry['name']} [{entry['mode']}] branch={branch}"
            f" | next: {entry['command']} (disputes={disputes}, owed={owed_count}, ready={ready})"
        )
    return "\n".join(lines) + "\n"


def _run_fleet(
    root: Path,
    repo_args: Sequence[str],
    *,
    offline: bool,
    as_json: bool,
) -> int:
    repos = discover_fleet_repos(root, repo_args)
    entries = fleet_entries(repos, offline=offline)
    if as_json:
        print(json.dumps({"fleet": entries}, indent=2))
    else:
        print(render_fleet_text(entries), end="")
    return 0


def main(argv: list[str]) -> int:
    import argparse  # noqa: PLC0415 # -- lazy import for fast startup

    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("--offline", action="store_true", help="read no tracker")
    parser.add_argument("--fast", action="store_true", help="skip hook probes and proposals")
    parser.add_argument("--json", action="store_true", dest="as_json")
    parser.add_argument("--decline", metavar="EVENT", help="the owner said no to this event")
    parser.add_argument("--summary", action="store_true", help="include compact state header")
    parser.add_argument("--fleet", action="store_true", help="summarize multiple repositories")
    parser.add_argument("--repo", action="append", default=[], help="repository path for fleet")
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    if options.decline:
        return decline(root, options.decline)
    if options.fleet or options.repo:
        return _run_fleet(root, options.repo, offline=options.offline, as_json=options.as_json)
    gh: preflight.Runner | None = None
    if not options.offline:
        import feature_preflight as preflight  # noqa: PLC0415 # -- lazy import for fast startup

        def run_gh(args: Sequence[str]) -> str | None:
            return preflight.run_gh(args, cwd=root)

        gh = run_gh
    step = decide(root, gh, fast=options.fast)
    also = [] if options.fast else _all_proposals(root)
    header = state_header(root, gh) if options.summary else None
    opts = blocked_options(root, step, header) if header is not None else []
    if options.as_json:
        payload: dict[str, object] = {**asdict(step), "also": also}
        if header is not None:
            payload["state"] = asdict(header)
            payload["options"] = opts
        print(json.dumps(payload, indent=2))
    else:
        if header is not None:
            print(format_state_header(header))
        print(f"next: {step.command}")
        print(f"why: {step.why}")
        print(f"then: {step.then}")
        for opt in opts:
            print(f"option: {opt}")
        for line in also:
            print(f"also: {line}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
