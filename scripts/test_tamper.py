#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import change_size
import gatelib

if TYPE_CHECKING:
    from collections.abc import Sequence

DELETED_FILE_TEXT = "(deleted test file)"
COMMENT_PREFIXES = ("#", "//", "/*", "*", "--", "<!--", "'''", '"""')
IMPORT_LINE = re.compile(r"^(?:(?:import|from|use|using|package|#include)\s|require\s+['\"])")
ASSERTION_PATTERN = re.compile(
    r"\bassert\w*!?"
    r"|\bexpect\s*\("
    r"|\bshould\b"
    r"|\bto(?:Be|Equal|Throw)\w*"
    r"|\braises\b"
    r"|\bt\.(?:Error|Fatal)\w*"
    r"|\brequire\."
    r"|\bverify\b"
    r"|\b(?:rejects|resolves)\b"
    r"|\bcheck\s*\("
    r"|==|!="
)
HUNK_HEADER = re.compile(r"^@@ -(\d+)(?:,\d+)? \+\d+(?:,\d+)? @@")


@dataclass(frozen=True)
class Finding:
    path: str
    line: int
    text: str
    deleted_file: bool = False

    def to_dict(self) -> dict[str, object]:
        return {
            "path": self.path,
            "line": self.line,
            "text": self.text,
            "deleted_file": self.deleted_file,
        }


def is_assertion_line(line: str) -> bool:
    stripped = line.strip()
    if not stripped or stripped.startswith(COMMENT_PREFIXES) or IMPORT_LINE.match(stripped):
        return False
    return ASSERTION_PATTERN.search(stripped) is not None


def _changed_status(root: Path, base: str, head: str | None) -> list[tuple[str, str]]:
    refs = [base] if head is None else [base, head]
    out = gatelib.git(root, "diff", "--name-status", "--no-renames", "-z", *refs) or ""
    fields = [part for part in out.split("\0") if part]
    return [(fields[index], fields[index + 1]) for index in range(0, len(fields) - 1, 2)]


def _parse_diff(diff_text: str) -> list[Finding]:
    findings: list[Finding] = []
    current_path = ""
    old_line = 0
    for raw in diff_text.splitlines():
        if raw.startswith("--- a/"):
            current_path = raw.removeprefix("--- a/")
        elif (hunk := HUNK_HEADER.match(raw)) is not None:
            old_line = int(hunk.group(1))
        elif current_path and raw.startswith("-") and not raw.startswith("---"):
            content = raw[1:]
            if is_assertion_line(content):
                findings.append(Finding(current_path, old_line, content.strip()))
            old_line += 1
    return findings


def detect(root: Path, base: str, head: str | None = "HEAD") -> list[Finding]:
    binding = gatelib.show(root, base, str(gatelib.BINDING))
    globs, _ = change_size.test_paths(binding)
    if not globs:
        return []
    findings: list[Finding] = []
    modified: list[str] = []
    for status, path in _changed_status(root, base, head):
        if status == "A" or not gatelib.matches(path, globs):
            continue
        if status == "D":
            findings.append(Finding(path, 0, DELETED_FILE_TEXT, deleted_file=True))
        else:
            modified.append(path)
    if not modified:
        return findings
    refs = [base] if head is None else [base, head]
    diff_text = (
        gatelib.git_raw(
            root,
            "-c",
            "core.quotepath=off",
            "--literal-pathspecs",
            "diff",
            "--unified=0",
            "--no-renames",
            *refs,
            "--",
            *modified,
        )
        or ""
    )
    findings.extend(_parse_diff(diff_text))
    return findings


def _format_finding(finding: Finding) -> str:
    if finding.deleted_file:
        return f"{finding.path}: {finding.text}"
    return f"{finding.path}:{finding.line}: {finding.text}"


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="test_tamper.py")
    parser.add_argument("--root", type=Path, default=Path())
    parser.add_argument("--base")
    parser.add_argument("--head", default="HEAD")
    parser.add_argument("--fail", action="store_true")
    parser.add_argument("--json", action="store_true")
    options = parser.parse_args(argv[1:] if argv is not None else None)
    root = options.root.resolve()
    base = gatelib.base_commit(root, options.base)
    if base is None:
        if options.json:
            print(json.dumps({"base": None, "head": options.head, "findings": []}))
        else:
            print("test-tamper: none: there is no commit to compare the tree with")
        return 0
    findings = detect(root, base, options.head)
    if options.json:
        payload = {
            "base": base,
            "head": options.head,
            "findings": [finding.to_dict() for finding in findings],
        }
        print(json.dumps(payload))
    elif not findings:
        print("test-tamper: none")
    else:
        for finding in findings:
            print(_format_finding(finding))
    return 1 if options.fail and findings else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
