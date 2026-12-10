import io
import json
import sys
from pathlib import Path

import pytest

import guard
import session

OLD_PYTHON = (3, 10, 0)


@pytest.fixture(autouse=True)
def path_is_restored(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(sys, "path", list(sys.path))


def stdin(monkeypatch: pytest.MonkeyPatch, text: str) -> None:
    monkeypatch.setattr(sys, "stdin", io.StringIO(text))


def reason(out: str) -> tuple[str, str]:
    answer = json.loads(out)["hookSpecificOutput"]
    return answer["permissionDecision"], answer["permissionDecisionReason"]


def test_the_guard_asks_when_python_is_too_old(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    stdin(monkeypatch, "{}")
    monkeypatch.setattr(sys, "version_info", OLD_PYTHON)
    assert guard.main() == 0
    decision, why = reason(capsys.readouterr().out)
    assert decision == "ask"
    assert why.endswith(", 3.11+ needed.")
    assert why.startswith("Ratchet guard could not run: python3 is ")


def test_the_guard_asks_when_the_hook_module_cannot_be_imported(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    stdin(monkeypatch, "{}")
    monkeypatch.setitem(sys.modules, "ratchet_guards.hook", None)
    assert guard.main() == 0
    decision, why = reason(capsys.readouterr().out)
    assert decision == "ask"
    assert why.startswith("Ratchet guard could not run: ModuleNotFoundError: ")


def test_the_guard_root_is_the_payload_cwd_then_the_project_directory_then_the_default() -> None:
    default = Path("/default")
    assert guard.root_of('{"cwd": "/a"}', {"CLAUDE_PROJECT_DIR": "/p"}, default) == Path("/a")
    assert guard.root_of('{"cwd": ""}', {"CLAUDE_PROJECT_DIR": "/p"}, default) == Path("/p")
    assert guard.root_of("[1]", {"CLAUDE_PROJECT_DIR": "/p"}, default) == Path("/p")
    assert guard.root_of("not json", {}, default) == default


def test_the_session_hook_reads_the_event_name_and_nothing_else() -> None:
    assert session.event_of('{"hook_event_name": "SubagentStart"}') == "SubagentStart"
    assert session.event_of('{"hook_event_name": 3}') == ""
    assert session.event_of("[]") == ""
    assert session.event_of("{not json") == ""


def test_the_session_hook_says_nothing_when_python_is_too_old(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    stdin(monkeypatch, "{}")
    monkeypatch.setattr(sys, "version_info", OLD_PYTHON)
    assert session.main() == 0
    assert capsys.readouterr().out == ""


def test_the_session_hook_says_nothing_when_the_session_module_fails(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    stdin(monkeypatch, json.dumps({"cwd": str(tmp_path)}))
    monkeypatch.setitem(sys.modules, "ratchet_guards.session", None)
    assert session.main() == 0
    assert capsys.readouterr().out == ""


def test_the_fallback_answers_antigravity_in_its_form() -> None:
    answer = json.loads(guard.fallback("no manifest", antigravity=True))
    assert answer == {
        "decision": "force_ask",
        "reason": "Ratchet guard could not run: no manifest.",
    }


def test_the_guard_fast_paths_trivial_noops_without_importing_hook(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delitem(sys.modules, "ratchet_guards.hook", raising=False)
    stdin(
        monkeypatch,
        json.dumps({"tool_name": "Bash", "tool_input": {"command": "echo hi"}, "cwd": "/work"}),
    )
    assert guard.main() == 0
    assert capsys.readouterr().out == ""
    assert "ratchet_guards.hook" not in sys.modules


def test_the_guard_fast_paths_antigravity_trivial_noops(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delitem(sys.modules, "ratchet_guards.hook", raising=False)
    payload = {
        "cwd": "/work",
        "toolCall": {"name": "run_command", "args": {"CommandLine": "true"}},
    }
    stdin(monkeypatch, json.dumps(payload))
    assert guard.main() == 0
    assert json.loads(capsys.readouterr().out) == {"decision": "ask"}
    assert "ratchet_guards.hook" not in sys.modules


def test_the_guard_does_not_fast_path_when_hook_is_blocked_or_command_has_meta(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setitem(sys.modules, "ratchet_guards.hook", None)
    stdin(
        monkeypatch,
        json.dumps({"tool_name": "Bash", "tool_input": {"command": "echo hi"}, "cwd": "/work"}),
    )
    assert guard.main() == 0
    decision, why = reason(capsys.readouterr().out)
    assert decision == "ask"
    assert why.startswith("Ratchet guard could not run: ModuleNotFoundError: ")


def test_trivial_noop_call_rejects_malformed_or_non_noop_payloads() -> None:
    assert guard.trivial_noop_call(
        {"tool_name": "Bash", "tool_input": {"command": "echo hi"}, "cwd": "/work"}
    )
    assert not guard.trivial_noop_call({"tool_name": "Bash", "tool_input": "x", "cwd": "/work"})
    assert not guard.trivial_noop_call(
        {"tool_name": "Bash", "tool_input": {"command": "echo hi > a"}, "cwd": "/work"}
    )
    assert not guard.trivial_noop_call(
        {"tool_name": "Bash", "tool_input": {"command": "ls"}, "cwd": "/work"}
    )
    assert not guard.trivial_noop_call(
        {"tool_name": "Bash", "tool_input": {"command": "   "}, "cwd": "/work"}
    )
    assert not guard.trivial_noop_call({"toolCall": "bad", "cwd": "/work"})
    assert not guard.trivial_noop_call({"toolCall": {"name": "run_command", "args": "bad"}})
    assert guard.trivial_noop_call(
        {"toolCall": {"name": "run_command", "args": {"Cwd": "/work", "command": "false"}}}
    )
    assert not guard.trivial_noop_call(
        {"toolCall": {"name": "run_command", "args": {"CommandLine": "echo hi"}}}
    )
