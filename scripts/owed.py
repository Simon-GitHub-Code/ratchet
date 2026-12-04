#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib
import plugin_pin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

LEDGER = Path("quality/owed.toml")
OWN = "owed"
COMMENTS = "comments"
GATE_RULES = frozenset({COMMENTS})
NEVER: dict[tuple[str, str | None], str] = {
    (OWN, None): "ratchet-lowered reads the ledger and is red on one that does not parse",
    ("settings", None): "settings-check is red on the same drift of the permission rules",
    ("incidents", None): "the incidents gate runs this one check alone",
    (
        "installs",
        "justfile",
    ): "each recipe it names is red in the merge's work tree and in CI as it stands",
    ("glossary", "GLOSSARY.md (or GLOSSARY-MAP.md)"): "prose is red without GLOSSARY.md",
    (
        "mutation_filter",
        None,
    ): "the changed-code mutation gate fails on the recipe, whatever the ledger says",
    ("quality", "quality/thresholds.toml"): "ratchet-lowered reads the file and is red without it",
    ("quality", "quality/mutation-register.toml"): "the mutation gates read the register",
    (
        "topology",
        None,
    ): "intra-part acyclicity and composition-root wiring are immediate anti-rot invariants"
    " (ADR 0107)",
    (
        "floor_proofs",
        None,
    ): "standard-stakes type-escape and silent-catch proofs are immediate floor invariants"
    " (ADR 0107)",
}
FILL_FIRST = frozenset(
    {
        "signs",
        "pins",
        "suppressions",
        "dependencies",
        "installs",
        "mutation",
        "changed_tests",
        "comments_section",
        "trigger_kinds",
        "documents",
    }
)
TABLE = "owed"
FIELDS = ("rule", "path", "problem", "since")

Key = tuple[str, str, str]


@dataclass(frozen=True, order=True)
class Entry:
    path: str
    rule: str
    problem: str
    since: str

    @property
    def key(self) -> Key:
        return (self.rule, self.path, self.problem)


@dataclass(frozen=True)
class Ledger:
    entries: tuple[Entry, ...]
    problems: tuple[str, ...]


def parse(text: str | None) -> Ledger:
    try:
        data = tomllib.loads(text or "")
    except tomllib.TOMLDecodeError as error:
        return Ledger((), (f"does not parse: {error}",))
    problems = [f"unknown key '{key}'" for key in sorted(set(data) - {TABLE})]
    tables = data.get(TABLE, [])
    if not isinstance(tables, list):
        return Ledger((), (*problems, f"'{TABLE}' is not an array of tables"))
    entries = []
    for number, table in enumerate(tables, start=1):
        if not isinstance(table, dict) or set(table) != set(FIELDS):
            got = sorted(table) if isinstance(table, dict) else type(table).__name__
            problems.append(f"entry {number} needs exactly {', '.join(FIELDS)}; it has {got}")
        elif not all(isinstance(table[field], str) and table[field] for field in FIELDS):
            problems.append(f"entry {number}: every field is a string that is not empty")
        else:
            entries.append(Entry(**{field: table[field] for field in FIELDS}))
    return Ledger(tuple(entries), tuple(problems))


def read(root: Path) -> Ledger:
    return parse(gatelib.read_text(root / LEDGER))


def fill_first(root: Path) -> list[Entry]:
    return [entry for entry in read(root).entries if entry.rule in FILL_FIRST]


def comments(root: Path) -> list[Entry]:
    return sorted(entry for entry in read(root).entries if entry.rule == COMMENTS)


def quoted(value: str) -> str:
    return json.dumps(value, ensure_ascii=False).replace("\x7f", "\\u007f")


def render(entries: Sequence[Entry]) -> str:
    blocks = [
        f"[[{TABLE}]]\n"
        + "".join(f"{field} = {quoted(getattr(entry, field))}\n" for field in FIELDS)
        for entry in sorted(entries)
    ]
    return "\n".join(blocks)


def excused(keys: Sequence[Key], entries: Sequence[Entry]) -> tuple[list[bool], Counter[Key]]:
    left = Counter(entry.key for entry in entries)
    owed = []
    for key in keys:
        hit = not never(key) and left[key] > 0
        left[key] -= hit
        owed.append(hit)
    return owed, +left


def never(key: Key) -> bool:
    rule, path, _ = key
    return (rule, None) in NEVER or (rule, path) in NEVER


BLOCK_START = re.compile(rf"^\[\[{TABLE}\]\]\n", re.MULTILINE)


def kept(found: Counter[Key]) -> gatelib.Want:
    def keep(text: str | None) -> str:
        ledger = parse(text)
        head, *blocks = BLOCK_START.split(text or "")
        if ledger.problems or len(blocks) != len(ledger.entries):
            return text or ""
        seen: Counter[Key] = Counter()
        flags = []
        for block in blocks:
            (entry,) = parse(f"[[{TABLE}]]\n{block}").entries
            seen[entry.key] += 1
            flags.append(entry.rule in GATE_RULES or seen[entry.key] <= found[entry.key])
        if all(flags):
            return text or ""
        body = [f"[[{TABLE}]]\n{block}" for block, keep in zip(blocks, flags, strict=True) if keep]
        if body and not flags[-1]:
            body[-1] = body[-1].rstrip("\n") + "\n"
        return head + "".join(body)

    return keep


def recorded(added: Sequence[Entry], gone: Sequence[Entry] = ()) -> gatelib.Want:
    def record(text: str | None) -> str:
        ledger = parse(text)
        entries = [*(Counter(ledger.entries) - Counter(gone)).elements(), *added]
        if ledger.problems or Counter(entries) == Counter(ledger.entries):
            return text or ""
        return render(entries)

    return record


def next_base(root: Path, branch: str | None = None) -> str | None:
    head = gatelib.git(root, "rev-parse", "--verify", "-q", "HEAD")
    on = gatelib.git(root, "rev-parse", "--abbrev-ref", "HEAD")
    for name in [branch] if branch else gatelib.default_branches(root):
        if (found := gatelib.git(root, "merge-base", "HEAD", name)) is not None:
            return head if on in (name, name.removeprefix("origin/")) else found
    return head


def brought(
    before: Sequence[Entry], after: Sequence[Entry], renamed: Mapping[str, str]
) -> tuple[Counter[Entry], list[tuple[Entry, Entry]]]:
    new = Counter(after) - Counter(before)
    left = Counter(before) - Counter(after)
    edits = []
    for entry in sorted(new.elements()):
        held = next(
            (
                old
                for old in sorted(left.elements())
                if (old.rule, old.problem) == (entry.rule, entry.problem)
                and entry.path in (old.path, renamed.get(old.path))
            ),
            None,
        )
        if held is not None:
            left[held] -= 1
            new[entry] -= 1
            edits.append((entry, held))
    return +new, edits


def moved(before: str | None, after: str | None, *, floor: str | None) -> plugin_pin.Pin | None:
    old, new = plugin_pin.pinned(before), plugin_pin.pinned(after)
    if new is None:
        return None
    if old is None:
        return new if floor is None or not below(new.version, floor) else None
    return new if plugin_pin.newer(new.version, old.version) else None


def below(version: str, floor: str) -> bool:
    return version != floor and plugin_pin.newer(version, floor) is not True


def followed(
    added: Counter[Entry], gone: Counter[Entry], renamed: Mapping[str, str]
) -> Counter[Entry]:
    moves: Counter[Entry] = Counter()
    left = Counter(gone)
    for entry in sorted(added.elements()):
        source = next(
            (
                old
                for old in sorted(left.elements())
                if renamed.get(old.path) == entry.path
                and (old.rule, old.problem, old.since) == (entry.rule, entry.problem, entry.since)
            ),
            None,
        )
        if source is not None:
            left[source] -= 1
            moves[entry] += 1
    return moves


def gated(entries: Counter[Entry], first_listed: str | None) -> list[str]:
    return [
        f"{LEDGER}: adds '{entry.problem}' for {entry.path} ({entry.rule})"
        + (
            "; only the adoption and the change that first fills the lister record what the"
            f" {entry.rule} gate finds, and this change is neither; an entry may only go"
            if first_listed is None
            else f" since '{entry.since}'; the change first fills the lister under the pin"
            f" {first_listed}, so what it records is owed since {first_listed}"
        )
        for entry in sorted(entries.elements())
        if entry.since != first_listed
    ]


def grown(
    before: Ledger,
    after: Ledger,
    *,
    binding: tuple[str | None, str | None],
    floor: str | None,
    exempt: tuple[str | None, Mapping[str, str]] | None = None,
) -> list[str]:
    problems = [f"{LEDGER}: {problem}" for problem in after.problems]
    first_listed, renamed = exempt or (None, {})
    new = Counter(after.entries) - Counter(before.entries)
    new -= followed(new, Counter(before.entries) - Counter(after.entries), renamed)
    own = Counter({entry: count for entry, count in new.items() if entry.rule in GATE_RULES})
    problems += gated(own, first_listed)
    added = sorted((new - own).elements())
    if not added:
        return problems
    pin = moved(*binding, floor=floor)
    if pin is None:
        old, now = (plugin_pin.pinned(text) for text in binding)
        why = (
            f"with a pin of {now.version}; {now.version} is older than the plugin in use, {floor},"
            " and from a base that pins nothing the ledger grows only with a pin at least as new"
            " as the plugin that judges it"
            if old is None and now is not None and floor is not None
            else f"without moving the plugin pin to a newer version ({pin_name(old)} at the merge"
            f" base, {pin_name(now)} here)"
        )
        return problems + [
            f"{LEDGER}: adds or changes '{entry.problem}' for {entry.path} ({entry.rule}) {why};"
            " an entry may only go"
            for entry in added
        ]
    return problems + [
        f"{LEDGER}: adds '{entry.problem}' for {entry.path} ({entry.rule}) since '{entry.since}';"
        f" the change moves the plugin pin to {pin.version}, so a new entry is owed since"
        f" {pin.version}"
        for entry in added
        if entry.since != pin.version
    ]


def pin_name(pin: plugin_pin.Pin | None) -> str:
    return f"{pin.version} at {pin.commit[:12]}" if pin else "no pin"


def summary(root: Path, *, waiting: Sequence[str] = ()) -> str | None:
    ledger = read(root)
    if ledger.problems:
        return (
            f"The list of what this project owes ({LEDGER}) cannot be read ({ledger.problems[0]}),"
            " so every check it held back is red until it reads again."
        )
    entries = ledger.entries
    if not entries:
        return None
    count = len(entries)
    things = "thing" if count == 1 else "things"
    latest = max(
        (entry.since for entry in entries),
        key=lambda version: tuple(int(part) for part in version.split(".") if part.isdigit()),
    )
    text = (
        f"{count} {things} this project owes since the upgrade to {latest}. None of them stops a"
        " merge, and between upgrades the list only gets shorter. Nothing fixes them by itself:"
        " ask an agent to."
    )
    if waiting:
        text += f" Checks that do not run until then: {', '.join(waiting)}."
    return text


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="owed.py")
    parser.add_argument("--root", type=Path, default=Path())
    parser.add_argument("--fill-first", action="store_true", help="list what an agent fills first")
    parser.add_argument("--comments", action="store_true", help="list the comments owed")
    options = parser.parse_args(argv[1:])
    root = options.root.resolve()
    if options.comments:
        for entry in comments(root):
            print(f"{entry.path}\t{entry.problem}")
        return 0
    if options.fill_first:
        for entry in fill_first(root):
            print(f"{entry.rule}\t{entry.path}\t{entry.problem}")
        return 0
    waiting: list[str] = []
    if read(root).entries:
        import conformance  # noqa: PLC0415

        waiting = conformance.not_running(root, conformance.findings(root))
    line = summary(root, waiting=waiting)
    if line:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
