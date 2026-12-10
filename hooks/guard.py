#!/usr/bin/env python3
import json
import os
import sys
from collections.abc import Mapping
from pathlib import Path

HOOKS = Path(__file__).resolve().parent
MINIMUM_PYTHON = (3, 11)
ANTIGRAVITY_CALL = "toolCall"
ANTIGRAVITY_NO_RULE = '{"decision": "ask"}\n'
_BASH_TOOLS = frozenset({"Bash", "run_terminal_command", "Shell", "run_command"})
_TRIVIAL_NOOPS = frozenset({"echo", "true", "false", ":"})
_SHELL_META = frozenset("|&;<>()$`'\"\\{}\n\r#*?[~=")


def _command_fields(payload: dict[str, object]) -> tuple[object, object, object]:
    if ANTIGRAVITY_CALL not in payload:
        tool_input = payload.get("tool_input")
        command = tool_input.get("command") if isinstance(tool_input, dict) else None
        return payload.get("tool_name"), payload.get("cwd"), command
    call = payload.get(ANTIGRAVITY_CALL)
    if not isinstance(call, dict):
        return None, None, None
    args = call.get("args")
    if not isinstance(args, dict):
        return None, None, None
    own = args.get("Cwd")
    cwd = own if isinstance(own, str) and own else payload.get("cwd")
    command = args.get("CommandLine") if "CommandLine" in args else args.get("command")
    return call.get("name"), cwd, command


def trivial_noop_call(payload: dict[str, object]) -> bool:
    tool, cwd, command = _command_fields(payload)
    if (
        tool not in _BASH_TOOLS
        or not isinstance(cwd, str)
        or not isinstance(command, str)
        or _SHELL_META.intersection(command)
    ):
        return False
    words = command.split()
    return bool(words) and words[0] in _TRIVIAL_NOOPS


def _hook_available() -> bool:
    if "ratchet_guards.hook" in sys.modules:
        return sys.modules["ratchet_guards.hook"] is not None
    return (HOOKS / "ratchet_guards" / "hook.py").is_file()


def payload_of(text: str) -> dict[str, object]:
    try:
        payload = json.loads(text)
    except ValueError:
        return {}
    return payload if isinstance(payload, dict) else {}


def fallback(problem: str, *, antigravity: bool = False) -> str:
    because = f"Ratchet guard could not run: {problem}."
    if antigravity:
        return json.dumps({"decision": "force_ask", "reason": because})
    output = {
        "hookEventName": "PreToolUse",
        "permissionDecision": "ask",
        "permissionDecisionReason": because,
    }
    return json.dumps({"hookSpecificOutput": output})


def _root_from(payload: Mapping[str, object], environ: Mapping[str, str], default: Path) -> Path:
    cwd = payload.get("cwd")
    if isinstance(cwd, str) and cwd:
        return Path(cwd)
    project = environ.get("CLAUDE_PROJECT_DIR")
    return Path(project) if project else default


def root_of(text: str, environ: Mapping[str, str], default: Path) -> Path:
    return _root_from(payload_of(text), environ, default)


def main() -> int:
    text = sys.stdin.read()
    payload = payload_of(text)
    antigravity = ANTIGRAVITY_CALL in payload
    if sys.version_info < MINIMUM_PYTHON:
        problem = f"python3 is {sys.version.split()[0]}, 3.11+ needed"
        sys.stdout.write(fallback(problem, antigravity=antigravity) + "\n")
        return 0
    if trivial_noop_call(payload) and _hook_available():
        if antigravity:
            sys.stdout.write(ANTIGRAVITY_NO_RULE)
        return 0
    import io  # noqa: PLC0415 # -- only needed when delegating to the full guard

    root = _root_from(payload, os.environ, Path.cwd())
    sys.path.insert(0, str(HOOKS))
    try:
        from ratchet_guards.hook import main as guard  # noqa: PLC0415 # -- after the path set-up above
    except Exception as error:  # noqa: BLE001 # -- fail closed: a broken guard must reach a human
        problem = f"{type(error).__name__}: {error}"
        sys.stdout.write(fallback(problem, antigravity=antigravity) + "\n")
        return 0
    project = os.environ.get("CLAUDE_PROJECT_DIR")
    return guard(root, io.StringIO(text), project=Path(project) if project else None)


if __name__ == "__main__":
    raise SystemExit(main())
