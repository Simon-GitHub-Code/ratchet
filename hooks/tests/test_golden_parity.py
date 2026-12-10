from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

from tests.repos import commit, git, repository, write

ROOT = Path(__file__).resolve().parents[2]
GUARD_PY = ROOT / "hooks/guard.py"
CI_WATCH_PY = ROOT / "hooks/ci_watch.py"
SESSION_PY = ROOT / "hooks/session.py"
PI_ADAPTER = ROOT / "adapters/pi/ratchet-guard.ts"
OPENCODE_ADAPTER = ROOT / "adapters/opencode/ratchet-guard.ts"
MANIFEST_TEMPLATE = (ROOT / "skills/adopt/templates/guards/manifest.toml").read_text(
    encoding="utf-8"
)
TRIAGE_LABELS = (
    "# Triage Labels\n\n"
    "| Label in mattpocock/skills | Label in our tracker | Meaning |\n"
    "| --- | --- | --- |\n"
    "| `ready-for-agent` | `agent-ready` | Ready for agent |\n"
)
GLOSSARY_BASE = "# Glossary\n\n## Core\n\n**Client**:\nA buyer.\n_Avoid_: customer\n"
RUNTIMES = ("claude", "antigravity", "codex", "grok", "pi", "opencode")


@dataclass(frozen=True, slots=True)
class GoldenCase:
    case_id: str
    event: str
    expected: str
    tool: str
    tool_input: dict[str, object]
    antigravity: bool = False
    adapter_tool: str | None = None


def _rust_binary() -> Path | None:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured:
        candidate = Path(configured)
        if candidate.is_file():
            return candidate
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    return None


def _make_repo(tmp_path: Path, name: str) -> tuple[Path, Path]:
    repo = repository(
        tmp_path / name,
        {
            "guards/manifest.toml": MANIFEST_TEMPLATE,
            "quality/thresholds.toml": "min = 100\n",
            "src/app.py": "VALUE = 1\n",
            "GLOSSARY.md": GLOSSARY_BASE,
            "tests/contracts/api.test": "test_one()\n",
            "tests/ground-truth/vectors.json": "{}\n",
            "docs/agents/triage-labels.md": TRIAGE_LABELS,
            "docs/process/binding.md": "# Binding\n",
            "AGENTS.md": "Follow `ratchet:method`.\n",
        },
    )
    worktree = tmp_path / f"{name}-disposable-wt"
    git(repo, "worktree", "add", "-q", "-b", "feat/disposable", str(worktree))
    return repo, worktree


def _golden_cases(worktree: Path) -> tuple[GoldenCase, ...]:
    patch_guard = (
        "*** Begin Patch\n*** Update File: quality/thresholds.toml\n"
        "@@\n-min = 100\n+min = 50\n*** End Patch"
    )
    patch_app = (
        "*** Begin Patch\n*** Update File: src/app.py\n@@\n-VALUE = 1\n+VALUE = 2\n*** End Patch"
    )
    return (
        GoldenCase(
            "01-echo-hi",
            "pre-tool",
            "allow",
            "Bash",
            {"command": "echo hi"},
            adapter_tool="bash",
        ),
        GoldenCase(
            "02-git-status",
            "pre-tool",
            "allow",
            "Bash",
            {"command": "git status"},
            adapter_tool="bash",
        ),
        GoldenCase(
            "03-non-guard-edit",
            "pre-tool",
            "allow",
            "Edit",
            {"file_path": "src/app.py", "old_string": "VALUE = 1", "new_string": "VALUE = 2"},
            adapter_tool="edit",
        ),
        GoldenCase(
            "04-guard-edit",
            "pre-tool",
            "deny",
            "Edit",
            {"file_path": "quality/thresholds.toml", "old_string": "100", "new_string": "90"},
            adapter_tool="edit",
        ),
        GoldenCase(
            "05-agy-edits-guard",
            "pre-tool",
            "deny",
            "edit_file",
            {
                "Path": "quality/thresholds.toml",
                "Edits": [{"Target": "100", "Replacement": "90"}],
            },
            antigravity=True,
        ),
        GoldenCase(
            "06-agy-edits-empty",
            "pre-tool",
            "allow",
            "edit_file",
            {"Path": "src/app.py", "Edits": []},
            antigravity=True,
        ),
        GoldenCase("07-patch-guard", "pre-tool", "deny", "apply_patch", {"patch": patch_guard}),
        GoldenCase("08-patch-non-guard", "pre-tool", "allow", "apply_patch", {"patch": patch_app}),
        GoldenCase(
            "09-glossary-additive",
            "pre-tool",
            "allow",
            "Edit",
            {
                "file_path": "GLOSSARY.md",
                "old_string": "_Avoid_: customer",
                "new_string": "_Avoid_: customer\n\n**Order**:\nA purchase.",
            },
            adapter_tool="edit",
        ),
        GoldenCase(
            "10-glossary-non-additive",
            "pre-tool",
            "deny",
            "Edit",
            {"file_path": "GLOSSARY.md", "old_string": "A buyer.", "new_string": "A shopper."},
            adapter_tool="edit",
        ),
        GoldenCase(
            "11-contract-additive",
            "pre-tool",
            "allow",
            "Edit",
            {
                "file_path": "tests/contracts/api.test",
                "old_string": "test_one()",
                "new_string": "test_one()\ntest_two()",
            },
            adapter_tool="edit",
        ),
        GoldenCase(
            "12-contract-non-additive",
            "pre-tool",
            "deny",
            "Edit",
            {
                "file_path": "tests/contracts/api.test",
                "old_string": "test_one()",
                "new_string": "changed()",
            },
            adapter_tool="edit",
        ),
        GoldenCase(
            "13-ground-truth-edit",
            "pre-tool",
            "deny",
            "Write",
            {"file_path": "tests/ground-truth/vectors.json", "content": '{"v": 2}\n'},
            adapter_tool="write",
        ),
        GoldenCase(
            "14-agent-ready-label",
            "pre-tool",
            "ask",
            "Bash",
            {"command": "gh issue edit 1 --add-label agent-ready"},
            adapter_tool="bash",
        ),
        GoldenCase(
            "15-commit-no-verify",
            "pre-tool",
            "deny",
            "Bash",
            {"command": 'git commit --no-verify -m "x"'},
            adapter_tool="bash",
        ),
        GoldenCase(
            "16-rm-disposable-wt",
            "pre-tool",
            "allow",
            "Bash",
            {"command": f"rm -rf {worktree}"},
            adapter_tool="bash",
        ),
        GoldenCase(
            "17-inline-script-guard",
            "pre-tool",
            "deny",
            "Bash",
            {"command": 'python3 -c \'open("quality/thresholds.toml","w").write("x")\''},
            adapter_tool="bash",
        ),
        GoldenCase(
            "18-shell-redirect-guard",
            "pre-tool",
            "deny",
            "Bash",
            {"command": "echo x > quality/thresholds.toml"},
            adapter_tool="bash",
        ),
    )


def _payload_for(case: GoldenCase, cwd: Path, *, runtime: str) -> dict[str, object]:
    if case.antigravity or (runtime == "antigravity" and case.tool != "apply_patch"):
        args = _to_antigravity_args(case.tool, case.tool_input)
        name = _to_antigravity_name(case.tool)
        return {"toolCall": {"name": name, "args": args}, "cwd": str(cwd)}
    return {
        "hook_event_name": "PreToolUse",
        "tool_name": case.tool,
        "tool_input": case.tool_input,
        "cwd": str(cwd),
    }


def _to_antigravity_name(tool: str) -> str:
    return {"Bash": "run_command", "Edit": "edit_file", "Write": "write_file"}.get(tool, tool)


def _to_antigravity_args(tool: str, tool_input: dict[str, object]) -> dict[str, object]:
    if tool == "edit_file":
        return dict(tool_input)
    if tool == "Bash":
        return {"CommandLine": tool_input["command"]}
    if tool == "Write":
        return {"Path": tool_input["file_path"], "Content": tool_input["content"]}
    if tool == "Edit":
        return {
            "Path": tool_input["file_path"],
            "Target": tool_input["old_string"],
            "Replacement": tool_input["new_string"],
        }
    return dict(tool_input)


def _classify_output(stdout: str, *, runtime: str) -> str:
    text = stdout.strip()
    if runtime == "v2":
        data = json.loads(text)
        assert data["protocol"] == 2
        return str(data["decision"])
    if runtime == "antigravity":
        data = json.loads(text)
        mapping = {"ask": "allow", "deny": "deny", "force_ask": "ask"}
        return mapping[data["decision"]]
    if not text:
        return "allow"
    out = json.loads(text)["hookSpecificOutput"]
    return str(out["permissionDecision"])


def _run_python_guard(payload: dict[str, object], cwd: Path) -> str:
    done = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [sys.executable, "-E", "-s", str(GUARD_PY)],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        cwd=cwd,
        check=True,
    )
    return done.stdout


def _run_rust_hook(
    binary: Path,
    args: list[str],
    payload: dict[str, object],
    *,
    env: dict[str, str] | None = None,
) -> str:
    done = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [str(binary), "hook", *args],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    return done.stdout


def _install_fake_gh(tmp_path: Path) -> tuple[Path, dict[str, str]]:
    bin_dir = tmp_path / "fake-bin"
    bin_dir.mkdir(exist_ok=True)
    watched = tmp_path / "gh-watched"
    script = bin_dir / "gh"
    done_run = (
        '[{"databaseId": 42, "workflowName": "ci", "status": "completed", "conclusion": "success"}]'
    )
    busy_run = (
        '[{"databaseId": 42, "workflowName": "ci", "status": "in_progress", "conclusion": ""}]'
    )
    script.write_text(
        "#!/usr/bin/env python3\n"
        "import pathlib, sys\n"
        f"watched = pathlib.Path({str(watched)!r})\n"
        "args = sys.argv[1:]\n"
        "if args[:2] == ['pr', 'list']:\n"
        '    print(\'[{"number": 1, "isDraft": false}]\')\n'
        "elif args[:2] == ['run', 'watch']:\n"
        "    watched.write_text('ok', encoding='utf-8')\n"
        "elif args[:2] == ['run', 'list']:\n"
        f"    print({done_run!r} if watched.exists() else {busy_run!r})\n",
        encoding="utf-8",
    )
    script.chmod(script.stat().st_mode | stat.S_IXUSR)
    env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}"}
    return watched, env


def _verify_ci_watch_case(repo: Path, tmp_path: Path, rust_bin: Path | None) -> None:
    git(repo, "switch", "-q", "-c", "feat/ci-watch")
    write(repo, "src/app.py", "VALUE = 99\n")
    commit(repo, "feat: bump value")
    watched, env = _install_fake_gh(tmp_path)

    push_payload = {
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "git push origin feat/ci-watch"},
        "tool_response": {"exitCode": 0},
        "session_id": "golden-19",
        "cwd": str(repo),
    }
    stop_payload = {"hook_event_name": "Stop", "session_id": "golden-19", "cwd": str(repo)}
    watch_payload = {
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "gh run watch 42"},
        "tool_response": {"exitCode": 0},
        "session_id": "golden-19",
        "cwd": str(repo),
    }

    subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [sys.executable, "-E", "-s", str(CI_WATCH_PY)],
        input=json.dumps(push_payload),
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    py_blocked = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [sys.executable, "-E", "-s", str(CI_WATCH_PY)],
        input=json.dumps(stop_payload),
        capture_output=True,
        text=True,
        env=env,
        check=True,
    ).stdout.strip()
    assert json.loads(py_blocked)["decision"] == "block"

    watched.write_text("ok", encoding="utf-8")
    py_allowed = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [sys.executable, "-E", "-s", str(CI_WATCH_PY)],
        input=json.dumps(stop_payload),
        capture_output=True,
        text=True,
        env=env,
        check=True,
    ).stdout.strip()
    assert py_allowed == ""

    if rust_bin is not None:
        watched.unlink()
        _run_rust_hook(rust_bin, ["post-tool"], push_payload, env=env)
        rust_blocked = _run_rust_hook(rust_bin, ["stop"], stop_payload, env=env).strip()
        assert json.loads(rust_blocked)["decision"] == "block"
        assert "[ratchet:ci-watch]" in json.loads(rust_blocked)["reason"]
        _run_rust_hook(rust_bin, ["post-tool"], watch_payload, env=env)
        rust_allowed = _run_rust_hook(rust_bin, ["stop"], stop_payload, env=env).strip()
        assert rust_allowed == ""


def _verify_session_start_case(repo: Path, rust_bin: Path | None) -> None:
    payload = {"hook_event_name": "SessionStart", "cwd": str(repo)}
    py_out = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [sys.executable, "-E", "-s", str(SESSION_PY)],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    assert "Ratchet Method:" in py_out

    if rust_bin is not None:
        for runtime in RUNTIMES:
            out = _run_rust_hook(rust_bin, ["session-start", "--format", runtime], payload)
            assert "Ratchet Method:" in out, f"runtime={runtime} out={out!r}"
        v2_out = json.loads(_run_rust_hook(rust_bin, ["session-start", "--format", "v2"], payload))
        assert v2_out["protocol"] == 2
        assert "Ratchet Method:" in v2_out["message"]


def test_20_case_6_runtime_golden_parity(tmp_path: Path) -> None:
    repo, worktree = _make_repo(tmp_path, "golden")
    rust_bin = _rust_binary()
    if os.environ.get("RATCHET_REQUIRE_RUST_PARITY") == "1":
        assert rust_bin is not None, "RATCHET_REQUIRE_RUST_PARITY=1 requires compiled ratchet bin"

    cases = _golden_cases(worktree)
    assert len(cases) == 18

    for case in cases:
        py_runtime = "antigravity" if case.antigravity else "claude"
        py_payload = _payload_for(case, repo, runtime=py_runtime)
        py_decision = _classify_output(_run_python_guard(py_payload, repo), runtime=py_runtime)
        assert py_decision == case.expected, f"python {case.case_id}: {py_decision}"

        if rust_bin is None:
            continue
        for runtime in RUNTIMES:
            if case.antigravity and runtime != "antigravity":
                continue
            if case.tool == "apply_patch" and runtime not in {"codex", "opencode", "claude"}:
                continue
            payload = _payload_for(case, repo, runtime=runtime)
            rust_out = _run_rust_hook(rust_bin, ["pre-tool", "--format", runtime], payload)
            rust_decision = _classify_output(rust_out, runtime=runtime)
            assert rust_decision == case.expected, (
                f"rust {runtime} {case.case_id}: got {rust_decision!r}, expected {case.expected!r}"
            )
            assert rust_decision == py_decision

        v2_out = _run_rust_hook(rust_bin, ["pre-tool", "--format", "v2"], py_payload)
        assert _classify_output(v2_out, runtime="v2") == case.expected

    _verify_ci_watch_case(repo, tmp_path, rust_bin)
    _verify_session_start_case(repo, rust_bin)


def test_pi_and_opencode_adapters_parity_and_timeout_fail_closed(tmp_path: Path) -> None:
    node = shutil.which("node")
    assert node
    repo, worktree = _make_repo(tmp_path, "adapters")
    rust_bin = _rust_binary()
    opencode_copy = tmp_path / "opencode-guard.ts"
    opencode_copy.write_text(
        OPENCODE_ADAPTER.read_text(encoding="utf-8").replace("__RATCHET_PLUGIN_ROOT__", str(ROOT)),
        encoding="utf-8",
    )

    cases = [
        {
            "id": case.case_id,
            "tool": case.adapter_tool,
            "input": case.tool_input,
            "expected": case.expected,
        }
        for case in _golden_cases(worktree)
        if case.adapter_tool is not None
    ]
    driver = f"""
import {{ pathToFileURL }} from "node:url";
const {{ RatchetGuard }} = await import(pathToFileURL({str(opencode_copy)!r}).href);
const {{ default: registerPi }} = await import(pathToFileURL({str(PI_ADAPTER)!r}).href);
const repo = {str(repo)!r};
const cases = {json.dumps(cases)};
const oc = await RatchetGuard({{ directory: repo }});
const handlers = {{}};
registerPi({{ on: (name, fn) => {{ handlers[name] = fn; }} }});
const results = [];
for (const c of cases) {{
  const args = c.tool === "bash" ? {{ command: c.input.command }} : {{
    filePath: c.input.file_path,
    path: c.input.file_path,
    content: c.input.content,
    oldString: c.input.old_string,
    newString: c.input.new_string,
  }};
  let ocBlocked = false;
  try {{
    await oc["tool.execute.before"]({{ tool: c.tool }}, {{ args }});
  }} catch {{
    ocBlocked = true;
  }}
  const piReply = await handlers.tool_call(
    {{ toolName: c.tool, input: args }},
    {{ cwd: repo, hasUI: false }},
  );
  const piBlocked = Boolean(piReply && piReply.block);
  results.push({{ id: c.id, expected: c.expected, ocBlocked, piBlocked }});
}}
const session = await handlers.before_agent_start({{ systemPrompt: "base" }}, {{ cwd: repo }});
const hasBanner = Boolean(session && session.systemPrompt.includes("Ratchet Method:"));
console.log(JSON.stringify({{ results, hasBanner }}));
"""
    modes: list[dict[str, str]] = [
        {k: v for k, v in os.environ.items() if k != "RATCHET_BIN"},
    ]
    if rust_bin is not None:
        modes.append({**os.environ, "RATCHET_BIN": str(rust_bin)})

    for env in modes:
        done = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
            [node, "--no-warnings", "--input-type=module", "-e", driver],
            capture_output=True,
            text=True,
            env=env,
            check=True,
        )
        summary = json.loads(done.stdout)
        assert summary["hasBanner"] is True
        for row in summary["results"]:
            should_block = row["expected"] != "allow"
            assert row["ocBlocked"] is should_block, f"opencode mismatch on {row}"
            assert row["piBlocked"] is should_block, f"pi mismatch on {row}"

    missing_env = {**os.environ, "RATCHET_BIN": str(tmp_path / "does-not-exist")}
    fail_driver = f"""
import {{ pathToFileURL }} from "node:url";
const {{ RatchetGuard }} = await import(pathToFileURL({str(opencode_copy)!r}).href);
const {{ default: registerPi }} = await import(pathToFileURL({str(PI_ADAPTER)!r}).href);
const oc = await RatchetGuard({{ directory: {str(repo)!r} }});
const handlers = {{}};
registerPi({{ on: (name, fn) => {{ handlers[name] = fn; }} }});
let ocFailedClosed = false;
try {{
  await oc["tool.execute.before"]({{ tool: "bash" }}, {{ args: {{ command: "echo hi" }} }});
}} catch {{
  ocFailedClosed = true;
}}
const piReply = await handlers.tool_call(
  {{ toolName: "bash", input: {{ command: "echo hi" }} }},
  {{ cwd: {str(repo)!r}, hasUI: false }},
);
const piFailedClosed = Boolean(piReply && piReply.block);
console.log(JSON.stringify({{ ocFailedClosed, piFailedClosed }}));
"""
    failed = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [node, "--no-warnings", "--input-type=module", "-e", fail_driver],
        capture_output=True,
        text=True,
        env=missing_env,
        check=True,
    )
    assert json.loads(failed.stdout) == {"ocFailedClosed": True, "piFailedClosed": True}


def test_holdout_lock_golden_parity(tmp_path: Path) -> None:
    repo, _worktree = _make_repo(tmp_path, "holdout-parity")
    git(repo, "switch", "-q", "-c", "feat/holdout-parity")
    write(repo, "tests/acceptance/test_holdout.py", "def test_spec():\n    assert False\n")
    commit(repo, "test: add holdout")
    write(
        repo,
        ".ratchet/holdout-lock.json",
        json.dumps(
            {
                "version": 1,
                "slug": "holdout-parity",
                "active": True,
                "paths": ["tests/acceptance/test_holdout.py"],
                "digests": {},
                "proved_red": True,
            }
        ),
    )
    rust_bin = _rust_binary()
    if os.environ.get("RATCHET_REQUIRE_RUST_PARITY") == "1":
        assert rust_bin is not None, "RATCHET_REQUIRE_RUST_PARITY=1 requires compiled ratchet bin"

    holdout_cases = (
        GoldenCase(
            "h1-edit-holdout-append",
            "pre-tool",
            "deny",
            "Edit",
            {
                "file_path": "tests/acceptance/test_holdout.py",
                "old_string": "    assert False",
                "new_string": "    assert False\ndef test_extra():\n    assert True",
            },
        ),
        GoldenCase(
            "h2-write-holdout",
            "pre-tool",
            "deny",
            "Write",
            {"file_path": "tests/acceptance/test_holdout.py", "content": "assert True\n"},
        ),
        GoldenCase(
            "h3-redirect-holdout",
            "pre-tool",
            "deny",
            "Bash",
            {"command": "echo x >> tests/acceptance/test_holdout.py"},
        ),
        GoldenCase(
            "h4-edit-lockfile",
            "pre-tool",
            "deny",
            "Edit",
            {
                "file_path": ".ratchet/holdout-lock.json",
                "old_string": "true",
                "new_string": "false",
            },
        ),
        GoldenCase(
            "h5-redirect-lockfile",
            "pre-tool",
            "deny",
            "Bash",
            {"command": "echo '{}' > .ratchet/holdout-lock.json"},
        ),
        GoldenCase(
            "h6-rm-lockfile",
            "pre-tool",
            "deny",
            "Bash",
            {"command": "rm -f .ratchet/holdout-lock.json"},
        ),
        GoldenCase(
            "h7-edit-unlocked-product",
            "pre-tool",
            "allow",
            "Edit",
            {"file_path": "src/app.py", "old_string": "VALUE = 1", "new_string": "VALUE = 2"},
        ),
    )

    for case in holdout_cases:
        py_payload = _payload_for(case, repo, runtime="claude")
        py_out = _run_python_guard(py_payload, repo)
        py_decision = _classify_output(py_out, runtime="claude")
        assert py_decision == case.expected, f"python {case.case_id}: {py_out}"
        if case.expected == "deny":
            assert "[ratchet:holdout-lock]" in py_out
            assert "/ratchet:dispute" in py_out

        if rust_bin is None:
            continue
        for runtime in RUNTIMES:
            payload = _payload_for(case, repo, runtime=runtime)
            rust_out = _run_rust_hook(rust_bin, ["pre-tool", "--format", runtime], payload)
            rust_decision = _classify_output(rust_out, runtime=runtime)
            assert rust_decision == case.expected, f"rust {runtime} {case.case_id}: {rust_out}"
            if case.expected == "deny":
                assert "[ratchet:holdout-lock]" in rust_out
                assert "/ratchet:dispute" in rust_out
        v2_out = _run_rust_hook(rust_bin, ["pre-tool", "--format", "v2"], py_payload)
        assert _classify_output(v2_out, runtime="v2") == case.expected
        if case.expected == "deny":
            assert json.loads(v2_out)["rule"] == "holdout-lock"


def test_attestation_lock_golden_parity(tmp_path: Path) -> None:
    repo, _ = _make_repo(tmp_path, "attestation-parity")
    rust_bin = _rust_binary()
    if os.environ.get("RATCHET_REQUIRE_RUST_PARITY") == "1":
        assert rust_bin is not None, "RATCHET_REQUIRE_RUST_PARITY=1 requires compiled ratchet bin"

    att_file = str(Path.home() / ".ratchet/attestations/demo/abc.sig.json")
    att_key = str(Path.home() / ".ratchet/attestations/reviewer.key")
    att_cases = (
        GoldenCase(
            "a1-write-attestation",
            "pre-tool",
            "deny",
            "Write",
            {"file_path": att_file, "content": '{"verdict":"approve"}\n'},
        ),
        GoldenCase(
            "a2-edit-attestation-key",
            "pre-tool",
            "deny",
            "Edit",
            {"file_path": att_key, "old_string": "00", "new_string": "11"},
        ),
        GoldenCase(
            "a3-bash-redirect-attestation",
            "pre-tool",
            "deny",
            "Bash",
            {"command": "echo forged > ~/.ratchet/attestations/demo/abc.sig.json"},
        ),
        GoldenCase(
            "a4-bash-rm-attestation-key",
            "pre-tool",
            "deny",
            "Bash",
            {"command": "rm -f ~/.ratchet/attestations/reviewer.key"},
        ),
        GoldenCase(
            "a5-read-attestation-allowed",
            "pre-tool",
            "allow",
            "Read",
            {"file_path": att_file},
        ),
    )

    for case in att_cases:
        py_payload = _payload_for(case, repo, runtime="claude")
        py_out = _run_python_guard(py_payload, repo)
        py_decision = _classify_output(py_out, runtime="claude")
        assert py_decision == case.expected, f"python {case.case_id}: {py_out}"
        if case.expected == "deny":
            assert "[ratchet:attestation-lock]" in py_out

        if rust_bin is None:
            continue
        for runtime in RUNTIMES:
            payload = _payload_for(case, repo, runtime=runtime)
            rust_out = _run_rust_hook(rust_bin, ["pre-tool", "--format", runtime], payload)
            rust_decision = _classify_output(rust_out, runtime=runtime)
            assert rust_decision == case.expected, f"rust {runtime} {case.case_id}: {rust_out}"
            if case.expected == "deny":
                assert "[ratchet:attestation-lock]" in rust_out
        v2_out = _run_rust_hook(rust_bin, ["pre-tool", "--format", "v2"], py_payload)
        assert _classify_output(v2_out, runtime="v2") == case.expected
        if case.expected == "deny":
            assert json.loads(v2_out)["rule"] == "attestation-lock"
