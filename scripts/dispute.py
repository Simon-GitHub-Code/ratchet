#!/usr/bin/env python3
from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib

if TYPE_CHECKING:
    from collections.abc import Sequence

DISPUTES_DIR = Path("docs/disputes")
ID_PREFIX = re.compile(r"^(\d+)")
TITLE_LINE = re.compile(r"^#\s+(.+?)\s*$", re.MULTILINE)
STATUS_LINE = re.compile(r"^(-\s*Status:\s*)(\S+)(.*)$", re.IGNORECASE | re.MULTILINE)
RAISED_LINE = re.compile(r"^-\s*Raised by:\s*(.+?)\s*$", re.IGNORECASE | re.MULTILINE)
DATE_LINE = re.compile(r"^-\s*Date:\s*(.+?)\s*$", re.IGNORECASE | re.MULTILINE)
GATE_SECTION = re.compile(r"^##\s+Gate[ \t]*\n(.*?)(?=^##\s|\Z)", re.MULTILINE | re.DOTALL)
RESOLUTION_SECTION = re.compile(r"^##\s+Resolution\s*\n.*(?=\n##\s|\Z)", re.MULTILINE | re.DOTALL)
OUTCOMES = ("upheld", "rejected")


@dataclass(frozen=True, slots=True)
class Dispute:
    dispute_id: str
    slug: str
    path: str
    title: str
    status: str
    raised_by: str
    date: str
    gate: str

    def as_dict(self) -> dict[str, object]:
        return {
            "id": self.dispute_id,
            "slug": self.slug,
            "path": self.path,
            "title": self.title,
            "status": self.status,
            "raised_by": self.raised_by,
            "date": self.date,
            "gate": self.gate,
        }


def parse_dispute(root: Path, path: Path) -> Dispute:
    text = gatelib.read_text(path) or ""
    stem = path.stem
    id_match = ID_PREFIX.match(stem)
    dispute_id = id_match.group(1) if id_match else stem
    title_match = TITLE_LINE.search(text)
    status_match = STATUS_LINE.search(text)
    raised_match = RAISED_LINE.search(text)
    date_match = DATE_LINE.search(text)
    gate_match = GATE_SECTION.search(text)
    gate_line = ""
    if gate_match:
        first_lines = [line.strip() for line in gate_match.group(1).splitlines() if line.strip()]
        gate_line = first_lines[0] if first_lines else ""
    return Dispute(
        dispute_id=dispute_id,
        slug=stem,
        path=path.relative_to(root).as_posix(),
        title=title_match.group(1).strip() if title_match else stem,
        status=status_match.group(2).strip().lower() if status_match else "unknown",
        raised_by=raised_match.group(1).strip() if raised_match else "",
        date=date_match.group(1).strip() if date_match else "",
        gate=gate_line,
    )


@dataclass(frozen=True, slots=True)
class Resolution:
    outcome: str
    text: str
    link: str = ""
    decided: str | None = None
    force: bool = False


def list_disputes(root: Path, *, status: str = "all") -> list[Dispute]:
    folder = root / DISPUTES_DIR
    if not folder.is_dir():
        return []
    items: list[Dispute] = []
    wanted = status.lower()
    for path in sorted(folder.glob("*.md")):
        if path.is_symlink() or not path.is_file():
            continue
        item = parse_dispute(root, path)
        if wanted in ("all", item.status):
            items.append(item)
    return items


def find_dispute(root: Path, ref: str) -> tuple[Dispute, Path] | None:
    folder = root / DISPUTES_DIR
    if not folder.is_dir():
        return None
    normalized = ref.strip().lstrip("#")
    numeric = normalized.zfill(4) if normalized.isdigit() else ""
    for path in sorted(folder.glob("*.md")):
        if path.is_symlink() or not path.is_file():
            continue
        item = parse_dispute(root, path)
        rel = path.relative_to(root).as_posix()
        if normalized in (item.dispute_id, item.slug, path.name, rel) or (
            numeric and item.dispute_id == numeric
        ):
            return item, path
    return None


def resolve_dispute(
    root: Path,
    ref: str,
    decision: Resolution,
) -> tuple[Dispute | None, str]:
    if decision.outcome not in OUTCOMES:
        return (
            None,
            f"dispute: invalid outcome '{decision.outcome}'; expected {', '.join(OUTCOMES)}",
        )
    reason = decision.text.strip()
    if not reason:
        return None, "dispute: --resolution must not be empty"
    found = find_dispute(root, ref)
    if found is None:
        return None, f"dispute: '{ref}' not found under {DISPUTES_DIR}"
    item, path = found
    if item.status != "open" and not decision.force:
        return (
            None,
            f"dispute: {item.path} is already '{item.status}'; pass --force to overwrite",
        )
    text = gatelib.read_text(path) or ""
    date_str = decision.decided or dt.datetime.now(tz=dt.UTC).date().isoformat()
    if STATUS_LINE.search(text):
        updated = STATUS_LINE.sub(rf"\g<1>{decision.outcome}\g<3>", text, count=1)
    else:
        updated = f"- Status: {decision.outcome}\n\n{text}"
    block_lines = [
        "## Resolution",
        "",
        f"- Outcome: {decision.outcome}",
        f"- Decided: {date_str}",
    ]
    if decision.link.strip():
        block_lines.append(f"- Link: {decision.link.strip()}")
    block_lines.extend(["", reason, ""])
    block = "\n".join(block_lines)
    if RESOLUTION_SECTION.search(updated):
        updated = RESOLUTION_SECTION.sub(block.rstrip("\n"), updated, count=1)
    else:
        updated = f"{updated.rstrip()}\n\n{block}" if updated.strip() else block
    if not updated.endswith("\n"):
        updated += "\n"
    gatelib.atomic_write_bytes(path, updated.encode("utf-8"))
    return parse_dispute(root, path), ""


def render_list_text(items: Sequence[Dispute], *, all_count: int, open_count: int) -> str:
    header = f"disputes: {open_count} open, {all_count - open_count} closed ({all_count} total)"
    if not items:
        return header + "\n"
    lines = [header]
    for item in items:
        gate = f" | gate: {item.gate}" if item.gate else ""
        lines.append(f"- [{item.status}] {item.dispute_id}: {item.title} ({item.path}){gate}")
    return "\n".join(lines) + "\n"


def _cmd_list(root: Path, *, status: str, as_json: bool) -> int:
    all_items = list_disputes(root, status="all")
    open_count = sum(item.status == "open" for item in all_items)
    shown = all_items if status == "all" else [item for item in all_items if item.status == status]
    if as_json:
        payload = {
            "counts": {
                "open": open_count,
                "closed": len(all_items) - open_count,
                "total": len(all_items),
            },
            "disputes": [item.as_dict() for item in shown],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(render_list_text(shown, all_count=len(all_items), open_count=open_count), end="")
    return 0


def _cmd_show(root: Path, ref: str, *, as_json: bool) -> int:
    found = find_dispute(root, ref)
    if found is None:
        print(f"dispute: '{ref}' not found under {DISPUTES_DIR}", file=sys.stderr)
        return 1
    item, path = found
    body = gatelib.read_text(path) or ""
    if as_json:
        print(json.dumps({**item.as_dict(), "body": body}, indent=2))
    else:
        print(body, end="" if body.endswith("\n") else "\n")
    return 0


def _cmd_resolve(root: Path, options: argparse.Namespace) -> int:
    decision = Resolution(
        outcome=options.outcome,
        text=options.resolution,
        link=options.link,
        decided=options.date,
        force=options.force,
    )
    item, error = resolve_dispute(root, options.ref, decision)
    if item is None:
        print(error, file=sys.stderr)
        return 1
    if options.as_json:
        print(json.dumps(item.as_dict(), indent=2))
    else:
        print(f"dispute: resolved {item.dispute_id} ({item.path}) as {item.status}")
    return 0


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="dispute.py",
        description="List, inspect, and resolve Ratchet dispute records under docs/disputes/.",
    )
    parser.add_argument("--root", default=".")
    parser.add_argument("--json", action="store_true", dest="as_json")
    sub = parser.add_subparsers(dest="action")

    listed = sub.add_parser("list", help="list disputes")
    listed.add_argument("--status", choices=("open", "upheld", "rejected", "all"), default="open")
    listed.add_argument("--all", action="store_true", dest="show_all")

    shown = sub.add_parser("show", help="inspect a dispute record")
    shown.add_argument("ref", help="dispute number, slug, or path")

    resolved = sub.add_parser("resolve", help="resolve an open dispute")
    resolved.add_argument("ref", help="dispute number, slug, or path")
    resolved.add_argument("--outcome", choices=OUTCOMES, required=True)
    resolved.add_argument("--resolution", required=True)
    resolved.add_argument("--link", default="")
    resolved.add_argument("--date", default=None)
    resolved.add_argument("--force", action="store_true")
    return parser


def main(argv: list[str]) -> int:
    parser = _build_parser()
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    if options.action in (None, "list"):
        show_all = getattr(options, "show_all", False)
        status = "all" if show_all else getattr(options, "status", "open")
        return _cmd_list(root, status=status, as_json=options.as_json)
    if options.action == "show":
        return _cmd_show(root, options.ref, as_json=options.as_json)
    return _cmd_resolve(root, options)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
