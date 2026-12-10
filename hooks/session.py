#!/usr/bin/env python3
import importlib
import os
import sys
from pathlib import Path

from guard import MINIMUM_PYTHON, _root_from, payload_of

HOOKS = Path(__file__).resolve().parent
ANTIGRAVITY_EVENT = "hookEventName"
SUBAGENT_EVENT = "SubagentStart"


def event_of(text: str) -> str:
    payload = payload_of(text)
    event = payload.get("hook_event_name", payload.get(ANTIGRAVITY_EVENT))
    return event if isinstance(event, str) else ""


def main() -> int:
    if sys.version_info < MINIMUM_PYTHON:
        return 0
    text = sys.stdin.read()
    payload = payload_of(text)
    root = _root_from(payload, os.environ, Path.cwd())
    raw_event = payload.get("hook_event_name", payload.get(ANTIGRAVITY_EVENT))
    event = raw_event if isinstance(raw_event, str) else ""
    sys.path.insert(0, str(HOOKS))
    try:
        module = importlib.import_module("ratchet_guards.session")
        with module.cached_trees():
            if event != SUBAGENT_EVENT:
                module.record_plugin(root, HOOKS.parent)
            return module.main(root, event, antigravity=ANTIGRAVITY_EVENT in payload)
    except Exception:  # noqa: BLE001 # -- context only: a broken hook says nothing
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
