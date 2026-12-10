#!/usr/bin/env python3
import sys

MINIMUM_PYTHON = (3, 11)
_FAST_STOP = "Stop"
_FAST_POST = "PostToolUse"
_FAST_TRIGGERS = ("push", "pr", "\\u")
_ANTIGRAVITY_MARKERS = ("hookEventName", "toolCall")


def _can_skip_post_tool(text: str) -> bool:
    return (
        _FAST_POST in text
        and _FAST_STOP not in text
        and not any(token in text for token in _FAST_TRIGGERS)
    )


def main() -> int:
    if sys.version_info < MINIMUM_PYTHON:
        return 0
    text = sys.stdin.read()
    if _can_skip_post_tool(text):
        if any(marker in text for marker in _ANTIGRAVITY_MARKERS):
            sys.stdout.write("{}\n")
        return 0
    import importlib  # noqa: PLC0415 # -- deferred past the raw-stdin fast path
    import os  # noqa: PLC0415 # -- deferred past the raw-stdin fast path
    from pathlib import Path  # noqa: PLC0415 # -- deferred past the raw-stdin fast path

    from guard import payload_of, root_of  # noqa: PLC0415 # -- deferred past the raw-stdin fast path

    hooks = Path(__file__).resolve().parent
    payload = payload_of(text)
    root = root_of(text, os.environ, Path.cwd())
    sys.path.insert(0, str(hooks))
    try:
        module = importlib.import_module("ratchet_guards.ci_watch")
        return module.main(root, payload)
    except Exception:  # noqa: BLE001 # -- fail open: never trap a turn on a broken CI-watch hook
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
