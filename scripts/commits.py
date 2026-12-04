#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path

import gatelib

TYPES = (
    "build",
    "chore",
    "ci",
    "docs",
    "feat",
    "fix",
    "perf",
    "refactor",
    "revert",
    "style",
    "test",
)
SUBJECT = re.compile(rf"^(?:{'|'.join(TYPES)})(?:\([a-z0-9][a-z0-9/._-]*\))?!?: \S.*$")
MAX_SUBJECT = 72
SQUASH_NUMBER = re.compile(r" \(#\d+\)$")
PR_EVENTS = frozenset({"pull_request", "pull_request_target"})


def pr_title_from_event(root: Path) -> str | None:
    if os.environ.get("GITHUB_EVENT_NAME") not in PR_EVENTS:
        return None
    workspace = os.environ.get("GITHUB_WORKSPACE", "").strip()
    if workspace and root != Path(workspace).resolve():
        return None
    raw_path = os.environ.get("GITHUB_EVENT_PATH", "").strip()
    if not raw_path:
        return None
    try:
        payload = json.loads(Path(raw_path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    pr = payload.get("pull_request") if isinstance(payload, dict) else None
    title = pr.get("title") if isinstance(pr, dict) else None
    return title.strip() if isinstance(title, str) and title.strip() else None


def faults(subject: str) -> list[str]:
    found = []
    if not SUBJECT.match(subject):
        found.append(f"'{subject}': not `type(scope): summary` with a type in {', '.join(TYPES)}")
    written, number = SQUASH_NUMBER.sub("", subject), SQUASH_NUMBER.search(subject)
    if len(written) > MAX_SUBJECT:
        uncounted = f", not counting '{number.group()}'" if number else ""
        found.append(
            f"'{subject[:30]}...': {len(written)} characters, at most {MAX_SUBJECT}{uncounted}"
        )
    if subject.endswith("."):
        found.append(f"'{subject}': ends with a full stop")
    return found


def problems(subjects: list[str]) -> list[str]:
    return [fault for subject in subjects for fault in faults(subject)]


def subject_of(message: str) -> str | None:
    for line in message.splitlines():
        if line.strip() and not line.startswith("#"):
            return line.rstrip()
    return None


def merging(root: Path) -> bool:
    return gatelib.git(root, "rev-parse", "-q", "--verify", "MERGE_HEAD") is not None


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("--base")
    parser.add_argument("--message-file", type=Path)
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    if options.message_file is not None:
        subject = subject_of(options.message_file.read_text(encoding="utf-8", errors="replace"))
        checked = [] if subject is None or merging(root) else [subject]
        return gatelib.report("commits", problems(checked))
    base = gatelib.base_commit(root, options.base)
    if base is None:
        head = gatelib.git(root, "log", "-1", "--format=%s") or ""
        subjects = [head] if head else []
    else:
        subjects = gatelib.subjects(root, base)
    found = problems(subjects)
    title = pr_title_from_event(root)
    if title is not None:
        found.extend(f"PR title: {fault}" for fault in faults(title))
    return gatelib.report("commits", found, base)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
