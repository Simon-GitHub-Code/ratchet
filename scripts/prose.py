#!/usr/bin/env python3
from __future__ import annotations

import argparse
import re
import sys
from collections import Counter
from dataclasses import dataclass
from pathlib import Path

import gatelib

GLOSSARY = "GLOSSARY.md"
TERM = re.compile(r"^\*\*(.+?)\*\*:\s*$")
AVOID = re.compile(r"^_Avoid_:\s*(.+?)\s*$")
ALLOW = "glossary: allow"
DOCUMENTS = (".md", ".txt", ".rst", ".adoc")
COMMENT = re.compile(r"(?:^|\s)(?:#|//|/\*|\*|--|<!--)\s*(.*)$")
FENCE = re.compile(r"^[ \t]*(`{3,}|~{3,})(.*)$")
TICKS = re.compile(r"`+")


def strip_code(line: str) -> str:
    out: list[str] = []
    at = 0
    for match in TICKS.finditer(line):
        if match.start() < at:
            continue
        out.append(line[at : match.start()])
        ticks = match.group(0)
        close = re.search(rf"(?<!`){re.escape(ticks)}(?!`)", line[match.end() :])
        if close is None:
            out.append(ticks)
            at = match.end()
        else:
            out.append(" ")
            at = match.end() + close.end()
    out.append(line[at:])
    return "".join(out)


def avoided(glossary: str) -> dict[str, str]:
    words: dict[str, str] = {}
    term = "?"
    for line in glossary.splitlines():
        if match := TERM.match(line.strip()):
            term = match.group(1)
        elif match := AVOID.match(line.strip()):
            for word in match.group(1).split(","):
                cleaned = word.strip().strip("`*_").lower()
                if cleaned and not cleaned.startswith("<"):
                    words.setdefault(cleaned, term)
    return words


def pattern(words: dict[str, str]) -> re.Pattern[str] | None:
    if not words:
        return None
    alternatives = "|".join(re.escape(word) for word in sorted(words, key=len, reverse=True))
    return re.compile(rf"(?<![\w-])({alternatives})(?![\w-])", re.IGNORECASE)


def is_document(path: str) -> bool:
    return path.endswith(DOCUMENTS) and not path.rsplit("/", 1)[-1].startswith("GLOSSARY")


def is_scanned(path: str) -> bool:
    return not path.rsplit("/", 1)[-1].startswith("GLOSSARY")


@dataclass(frozen=True, slots=True)
class Hit:
    path: str
    line: int
    word: str
    term: str

    def __str__(self) -> str:
        return f"{self.path}:{self.line}: '{self.word}' is on the Avoid list of '{self.term}'"


def scan(path: str, text: str, *, found: re.Pattern[str], words: dict[str, str]) -> list[Hit]:
    document = is_document(path)
    fence: tuple[str, int] | None = None
    hits = []
    for number, line in enumerate(text.splitlines(), 1):
        if document:
            if match := FENCE.match(line):
                marker, rest = match.group(1), match.group(2)
                if fence is None:
                    if marker[0] == "~" or "`" not in rest:
                        fence = (marker[0], len(marker))
                        continue
                elif marker[0] == fence[0] and len(marker) >= fence[1] and not rest.strip():
                    fence = None
                    continue
            if fence is not None:
                continue
        if ALLOW in line:
            continue
        comment = COMMENT.search(line)
        raw = line if document else (comment.group(1) if comment else "")
        subject = strip_code(raw)
        hits += [
            Hit(path, number, match.group(1), words[match.group(1).lower()])
            for match in found.finditer(subject)
        ]
    return hits


def renames(root: Path, base: str) -> dict[str, str]:
    out = gatelib.git(root, "diff", "-M", "--name-status", "-z", base) or ""
    fields = out.split("\0")
    moved: dict[str, str] = {}
    index = 0
    while index < len(fields):
        status = fields[index]
        if status.startswith("R") and index + 2 < len(fields):
            moved[fields[index + 2]] = fields[index + 1]
            index += 3
        else:
            index += 2
    return moved


def _collect_hits(
    root: Path,
    paths: list[str],
    *,
    found: re.Pattern[str],
    words: dict[str, str],
    moved: dict[str, str],
) -> list[tuple[str, list[Hit]]]:
    scanned: list[tuple[str, list[Hit]]] = []
    for path in paths:
        if not is_scanned(path):
            continue
        text = gatelib.read_text(root / path)
        if text is None:
            continue
        now = scan(path, text, found=found, words=words)
        if now:
            scanned.append((moved.get(path, path), now))
    return scanned


def problems(root: Path, base: str | None = None) -> list[str]:
    glossary = gatelib.read_text(root / GLOSSARY)
    if glossary is None:
        return [f"{GLOSSARY}: missing"]
    words = avoided(glossary)
    found = pattern(words)
    if found is None:
        return []
    paths = gatelib.changed_paths(root, base) if base is not None else gatelib.tracked_paths(root)
    moved = renames(root, base) if base is not None and paths else {}
    scanned = _collect_hits(root, paths, found=found, words=words, moved=moved)
    prior = (
        gatelib.show_many(root, base, (old for old, _ in scanned))
        if base is not None and scanned
        else {}
    )
    hits: list[Hit] = []
    for old_path, now in scanned:
        earlier = Counter(
            hit.word.lower()
            for hit in scan(old_path, prior.get(old_path) or "", found=found, words=words)
        )
        current = Counter(hit.word.lower() for hit in now)
        hits += [hit for hit in now if current[hit.word.lower()] > earlier[hit.word.lower()]]
    return [str(hit) for hit in hits]


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    return gatelib.report("prose", problems(root, gatelib.base_commit(root)))


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
