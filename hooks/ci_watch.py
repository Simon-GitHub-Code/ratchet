#!/usr/bin/env python3
import importlib
import os
import sys
from pathlib import Path

from guard import MINIMUM_PYTHON, payload_of, root_of

HOOKS = Path(__file__).resolve().parent


def main() -> int:
    if sys.version_info < MINIMUM_PYTHON:
        return 0
    text = sys.stdin.read()
    payload = payload_of(text)
    root = root_of(text, os.environ, Path.cwd())
    sys.path.insert(0, str(HOOKS))
    try:
        module = importlib.import_module("ratchet_guards.ci_watch")
        return module.main(root, payload)
    except Exception:  # noqa: BLE001 # -- fail open: never trap a turn on a broken CI-watch hook
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
