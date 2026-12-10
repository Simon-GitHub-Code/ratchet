from __future__ import annotations

import hashlib
import json
import os
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib
import triggers

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "hooks"))
from ratchet_guards.events import FEATURE_STARTS

if TYPE_CHECKING:
    import feature_preflight as preflight

QUEUE = "queue"
QUARANTINE = "quarantine.json"
SIZE, QUESTIONS, GUARD, DESIGN = "size", "questions", "guard", "design"
SPLIT = "split"
ERRORED = "errored"
REASON_ROW = re.compile(r"\s*(?:[-*]\s+)?`?([a-z][a-z-]*)`?\s*:")
MECHANICAL = frozenset({"behind", "moved", "conflict", "gates", "refs", "unproven", ERRORED})
TRANSIENT = frozenset({"transient", "flake", "ci-flake", "rebase"})
RETRIES = 3
TRANSIENT_RETRIES = 2


def code_of(line: str) -> str:
    found = REASON_ROW.match(line)
    return found.group(1) if found else line.split(":", 1)[0]


def mechanical(reasons: list[str]) -> bool:
    return bool(reasons) and all(code_of(reason) in MECHANICAL for reason in reasons)


def transient(reasons: list[str]) -> bool:
    return bool(reasons) and all(code_of(reason) in TRANSIENT for reason in reasons)


def digest(ticket: preflight.Ticket) -> str:
    return hashlib.sha256(ticket.body.encode()).hexdigest()


def edited(note: dict[str, object], ticket: preflight.Ticket) -> bool:
    return note.get("digest") != digest(ticket)


def tip(root: Path) -> str | None:
    for ref in gatelib.default_branches(root):
        if ref.startswith("origin/") and not gatelib.has_refs(root, f"refs/remotes/{ref}"):
            continue
        found = gatelib.git(root, "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}")
        if found:
            return found
    return None


def caused(root: Path, note: dict[str, object]) -> bool:
    paths, base, now = texts(note.get("causes")), note.get("base"), tip(root)
    if not paths or not isinstance(base, str) or now is None:
        return False
    return bool(gatelib.git(root, "diff", "--name-only", base, now, "--", *paths))


def loaded(text: str | None) -> dict[str, object]:
    try:
        data: object = json.loads(text or "")
    except ValueError:
        return {}
    return data if isinstance(data, dict) else {}


def texts(value: object) -> list[str]:
    return [item for item in value if isinstance(item, str)] if isinstance(value, list) else []


def tables(value: object) -> list[dict[str, object]]:
    return [item for item in value if isinstance(item, dict)] if isinstance(value, list) else []


def note_path(root: Path, branch: str) -> Path:
    return gatelib.state_dir(root) / QUEUE / "tickets" / f"{branch.replace('/', '-')}.json"


def quarantine_path(root: Path) -> Path:
    return gatelib.state_dir(root) / QUEUE / QUARANTINE


def read_quarantine(root: Path) -> dict[str, dict[str, object]]:
    raw = loaded(gatelib.read_text(quarantine_path(root)))
    return {k: v for k, v in raw.items() if isinstance(v, dict)}


def record_quarantine(root: Path, branch: str, entry: dict[str, object]) -> None:
    current = read_quarantine(root)
    current[branch] = entry
    gatelib.atomic_write(
        quarantine_path(root),
        json.dumps(current, indent=2, sort_keys=True) + "\n",
    )


def clear_quarantine(root: Path, branch: str) -> None:
    path = quarantine_path(root)
    if not path.is_file():
        return
    current = read_quarantine(root)
    if branch not in current:
        return
    del current[branch]
    gatelib.atomic_write(path, json.dumps(current, indent=2, sort_keys=True) + "\n")


def quarantined_hold(root: Path, branch: str, ticket: preflight.Ticket) -> Hold | None:
    entry = read_quarantine(root).get(branch)
    if entry is None or edited(entry, ticket):
        return None
    return Hold(texts(entry.get("reasons")), [], [])


def feature_start_name(branch: str) -> str:
    return f"{FEATURE_STARTS}/{branch.replace('/', '-')}.json"


def feature_start_path(root: Path, branch: str) -> Path | None:
    common = gatelib.git(root, "rev-parse", "--path-format=absolute", "--git-common-dir")
    if not common:
        return None
    return Path(common) / feature_start_name(branch)


def record_feature_start(root: Path, branch: str, start: dict[str, object]) -> None:
    path = feature_start_path(root, branch)
    if path is not None:
        write_note(path, {"branch": branch, "worktree": str(root), "start": start})


def pass_feature_start(root: Path, branch: str) -> None:
    path = feature_start_path(root, branch)
    if path is not None and path.is_file():
        write_note(path, {**loaded(gatelib.read_text(path)), "passed": True})


def gate_feature_start(root: Path, branch: str, tree: Path, *, passed: bool) -> bool:
    path = feature_start_path(root, branch)
    if path is None or not path.is_file():
        return False
    note = loaded(gatelib.read_text(path))
    where = note.get("worktree")
    if not isinstance(where, str) or (note.get("passed") is True) == passed:
        return False
    if Path(where).resolve() != tree.resolve():
        return False
    kept = {k: v for k, v in note.items() if k != "passed"}
    write_note(path, {**kept, "passed": True} if passed else kept)
    return True


def read_note(root: Path, branch: str) -> dict[str, object]:
    return loaded(gatelib.read_text(note_path(root, branch)))


def write_note(path: Path, note: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    staged = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    staged.write_text(json.dumps(note, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    staged.replace(path)


def safeguarded(root: Path, note: dict[str, object]) -> bool:
    owes, reviews = set(texts(note.get("owes"))), set(texts(note.get("reviews")))
    if not owes and not reviews:
        return False
    if owes & {row.name for row in triggers.owed(root)}:
        return False
    return not reviews & {review.name for review in triggers.reviews_owed(root)}


def holds_of(result: dict[str, object]) -> list[str]:
    found = [SIZE] if result.get("tooLarge") else []
    found += [QUESTIONS] if result.get("openQuestions") else []
    found += [DESIGN] if result.get("designApprovalRequired") else []
    guarded = result.get("guardEdits") or result.get("disputes")
    return found + ([GUARD] if guarded else [])


def causes_of(result: dict[str, object]) -> list[str]:
    edits = [edit.get("path") for edit in tables(result.get("guardEdits"))]
    disputes = tables(result.get("disputes"))
    filed = [dispute.get("path") for dispute in disputes]
    covered = [path for dispute in disputes for path in texts(dispute.get("guardPathsCovered"))]
    paths = [*edits, *filed, *covered]
    return list(dict.fromkeys(path for path in paths if isinstance(path, str) and path))


@dataclass(frozen=True)
class Hold:
    reasons: list[str]
    kinds: list[str]
    owes: list[str]
    reviews: list[str] = field(default_factory=list)
    based: bool = True


def split_into(root: Path, branch: str, ticket: preflight.Ticket) -> list[str] | None:
    note = read_note(root, branch)
    if note.get("outcome") != SPLIT or (ticket.is_open and note.get("digest") != digest(ticket)):
        return None
    return texts(note.get("children"))


def met(root: Path, note: dict[str, object], ticket: preflight.Ticket, *, kind: str) -> bool:
    if kind == GUARD and isinstance(note.get("base"), str):
        return caused(root, note)
    return edited(note, ticket)


def held(root: Path, branch: str, ticket: preflight.Ticket) -> Hold | None:
    note = read_note(root, branch)
    if note.get("hold") is not True:
        return quarantined_hold(root, branch, ticket)
    kinds = texts(note.get("holds"))
    owes, reviews = texts(note.get("owes")), texts(note.get("reviews"))
    unmet = [kind for kind in kinds if not met(root, note, ticket, kind=kind)]
    owing = bool(owes or reviews) and not (edited(note, ticket) or safeguarded(root, note))
    other = not (kinds or owes or reviews) and not (edited(note, ticket) or caused(root, note))
    if not (unmet or owing or other):
        return None
    return Hold(
        texts(note.get("reasons")),
        unmet,
        owes if owing else [],
        reviews if owing else [],
        based=isinstance(note.get("base"), str),
    )
