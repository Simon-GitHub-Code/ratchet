#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import re
import sys
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import gatelib

RUNS_DIR = "runs"
SCHEMA = 1
NON_KEY = re.compile(r"[^A-Za-z0-9._-]+")


def ticket_key(ref: str) -> str:
    cleaned = ref.strip().lstrip("#").removesuffix(".md")
    key = NON_KEY.sub("-", cleaned).strip(".-")
    return key or "ticket"


def checkpoint_path(root: Path, ref: str) -> Path:
    return gatelib.state_dir(root) / RUNS_DIR / f"{ticket_key(ref)}.json"


def load(root: Path, ref: str) -> dict[str, Any] | None:
    path = checkpoint_path(root, ref)
    text = gatelib.read_text(path)
    if text is None:
        return None
    try:
        data: object = json.loads(text)
    except ValueError:
        return None
    if not isinstance(data, dict) or data.get("schema") != SCHEMA:
        return None
    return data


def save(root: Path, ref: str, data: dict[str, Any]) -> Path:
    path = checkpoint_path(root, ref)
    payload = {
        **data,
        "schema": SCHEMA,
        "ref": ref,
        "updatedAt": datetime.now(tz=UTC).isoformat(timespec="seconds"),
    }
    gatelib.atomic_write(path, json.dumps(payload, indent=2, sort_keys=True) + "\n")
    return path


def clear(root: Path, ref: str) -> bool:
    path = checkpoint_path(root, ref)
    if not path.is_file():
        return False
    path.unlink()
    return True


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="run_checkpoint.py")
    parser.add_argument("action", choices=["path", "show", "clear"])
    parser.add_argument("ref")
    parser.add_argument("--root", default=".")
    options = parser.parse_args(argv)
    root = Path(options.root).resolve()
    if options.action == "path":
        print(checkpoint_path(root, options.ref))
        return 0
    if options.action == "clear":
        removed = clear(root, options.ref)
        print("cleared" if removed else "none")
        return 0
    found = load(root, options.ref)
    if found is None:
        return 1
    print(json.dumps(found, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
