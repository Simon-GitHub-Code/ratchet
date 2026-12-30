import contextlib
import functools
import hashlib
import http.server
import json
import os
import platform
import shutil
import subprocess
import tarfile
import threading
from collections.abc import Iterator
from pathlib import Path

import pytest
from hooks.tests import repos

ROOT = Path(__file__).resolve().parents[2]
HOOK_SH = ROOT / "hooks/ratchet-hook.sh"


def _run_hook(
    args: list[str],
    *,
    env: dict[str, str],
    stdin_text: str = "",
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603 # -- fixed hook entrypoint
        [str(HOOK_SH), *args],
        input=stdin_text,
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )


def _clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    base = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": os.environ.get("HOME", "/tmp"),  # noqa: S108 # -- fallback home only
        "CLAUDE_PLUGIN_ROOT": str(ROOT),
    }
    if extra:
        base.update(extra)
    return base


def test_resolve_returns_configured_ratchet_binary(ratchet_bin: Path) -> None:
    res = _run_hook(["--resolve"], env=_clean_env({"RATCHET_BIN": str(ratchet_bin)}))
    assert res.returncode == 0, res.stderr
    assert Path(res.stdout.strip()) == ratchet_bin


def test_all_five_hook_events_execute_real_ratchet_binary(
    ratchet_bin: Path, tmp_path: Path
) -> None:
    env = _clean_env({"RATCHET_BIN": str(ratchet_bin)})
    cwd = str(tmp_path)

    allow_payload = json.dumps(
        {
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hi"},
            "cwd": cwd,
        }
    )
    allowed = _run_hook(["pre-tool"], env=env, stdin_text=allow_payload)
    assert allowed.returncode == 0, allowed.stderr
    assert "deny" not in allowed.stdout

    deny_payload = json.dumps(
        {
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "git push --force origin main"},
            "cwd": cwd,
        }
    )
    denied = _run_hook(["pre-tool"], env=env, stdin_text=deny_payload)
    assert denied.returncode == 0, denied.stderr
    parsed = json.loads(denied.stdout)
    decision = parsed["hookSpecificOutput"]
    assert decision["permissionDecision"] == "deny"
    assert "[ratchet:" in decision["permissionDecisionReason"]

    post_payload = json.dumps(
        {
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo hi"},
            "cwd": cwd,
        }
    )
    assert _run_hook(["post-tool"], env=env, stdin_text=post_payload).returncode == 0

    stop_payload = json.dumps({"hook_event_name": "Stop", "cwd": cwd})
    assert _run_hook(["stop"], env=env, stdin_text=stop_payload).returncode == 0

    session_payload = json.dumps({"hook_event_name": "SessionStart", "cwd": str(ROOT)})
    sess = _run_hook(["session-start"], env=env, stdin_text=session_payload)
    assert sess.returncode == 0, sess.stderr
    assert "The stance" in sess.stdout

    sub_payload = json.dumps({"hook_event_name": "SubagentStart", "cwd": str(ROOT)})
    sub = _run_hook(["subagent-start"], env=env, stdin_text=sub_payload)
    assert sub.returncode == 0, sub.stderr
    assert "The stance" in sub.stdout


def test_missing_binary_fails_closed_on_pre_tool_and_resolve(tmp_path: Path) -> None:
    empty_bin = tmp_path / "empty-bin"
    empty_bin.mkdir()
    for tool in ("dirname", "head", "sed", "uname"):
        found = shutil.which(tool)
        if found:
            (empty_bin / tool).symlink_to(found)
    env = _clean_env(
        {
            "PATH": str(empty_bin),
            "RATCHET_BIN": "",
            "RATCHET_BIN_CACHE_DIR": str(tmp_path / "cache"),
            "RATCHET_OFFLINE": "1",
        }
    )

    resolve = _run_hook(["--resolve"], env=env)
    assert resolve.returncode == 2
    assert "compiled ratchet binary not found" in resolve.stderr

    pre = _run_hook(["pre-tool"], env=env, stdin_text="{}")
    assert pre.returncode == 2
    assert "compiled ratchet binary not found" in pre.stderr

    for event in ("post-tool", "stop", "session-start", "subagent-start"):
        res = _run_hook([event], env=env, stdin_text="{}")
        assert res.returncode == 0, (event, res.stderr)


def _current_target() -> str | None:
    system = platform.system()
    machine = platform.machine().lower()
    mapping = {
        ("Linux", "x86_64"): "linux-x86_64",
        ("Linux", "amd64"): "linux-x86_64",
        ("Linux", "aarch64"): "linux-aarch64",
        ("Linux", "arm64"): "linux-aarch64",
        ("Darwin", "arm64"): "macos-aarch64",
        ("Darwin", "aarch64"): "macos-aarch64",
        ("Darwin", "x86_64"): "macos-x86_64",
        ("Darwin", "amd64"): "macos-x86_64",
    }
    return mapping.get((system, machine))


def _stage_clean_path(tmp_path: Path) -> Path:
    clean_path = tmp_path / "bin"
    clean_path.mkdir()
    tools = (
        "awk",
        "chmod",
        "cp",
        "curl",
        "dirname",
        "gzip",
        "head",
        "mkdir",
        "mktemp",
        "mv",
        "rm",
        "sed",
        "sha256sum",
        "shasum",
        "tar",
        "uname",
    )
    for tool in tools:
        found = shutil.which(tool)
        if found:
            (clean_path / tool).symlink_to(found)
    return clean_path


@contextlib.contextmanager
def _serve_release_tarball(
    tmp_path: Path,
    ratchet_bin: Path,
    *,
    version: str,
    target: str,
) -> Iterator[str]:
    asset = f"ratchet-{version}-{target}.tar.gz"
    release_dir = tmp_path / "www" / f"v{version}"
    release_dir.mkdir(parents=True)
    tar_path = release_dir / asset
    with tarfile.open(tar_path, "w:gz") as archive:
        archive.add(ratchet_bin, arcname="ratchet")
    digest = hashlib.sha256(tar_path.read_bytes()).hexdigest()
    (release_dir / "SHA256SUMS").write_text(f"{digest}  {asset}\n", encoding="utf-8")

    class QuietHandler(http.server.SimpleHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:  # noqa: A002, ARG002
            return

    handler = functools.partial(QuietHandler, directory=str(tmp_path / "www"))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_address[1]}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def test_on_demand_download_verifies_sha256_and_caches_binary(
    ratchet_bin: Path, tmp_path: Path
) -> None:
    target = _current_target()
    if target is None or shutil.which("curl") is None:
        pytest.skip("unsupported platform or curl absent")
    version = json.loads((ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))[
        "version"
    ]
    with _serve_release_tarball(tmp_path, ratchet_bin, version=version, target=target) as base_url:
        cache_dir = tmp_path / "cache"
        env = _clean_env(
            {
                "PATH": str(_stage_clean_path(tmp_path)),
                "RATCHET_BIN": "",
                "RATCHET_BIN_CACHE_DIR": str(cache_dir),
                "RATCHET_RELEASE_BASE_URL": base_url,
            }
        )
        res = _run_hook(["--resolve"], env=env)
        assert res.returncode == 0, res.stderr
        resolved = Path(res.stdout.strip())
        assert resolved == cache_dir / version / target / "ratchet"
        assert resolved.is_file()
        ver = subprocess.run(  # noqa: S603 # -- verified downloaded binary
            [str(resolved), "version", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        assert json.loads(ver.stdout)["version"] == version


def test_stale_path_binary_downloads_matching_version_and_falls_back_offline(
    ratchet_bin: Path, tmp_path: Path
) -> None:
    target = _current_target()
    if target is None or shutil.which("curl") is None:
        pytest.skip("unsupported platform or curl absent")
    version = json.loads((ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))[
        "version"
    ]
    clean_path = _stage_clean_path(tmp_path)
    stale_bin = clean_path / "ratchet"
    stale_bin.write_text("#!/bin/sh\necho 'ratchet 1.0.3 (linux-x86_64)'\n", encoding="utf-8")
    stale_bin.chmod(0o700)

    with _serve_release_tarball(tmp_path, ratchet_bin, version=version, target=target) as base_url:
        cache_dir = tmp_path / "cache"
        env = _clean_env(
            {
                "PATH": str(clean_path),
                "RATCHET_BIN": "",
                "RATCHET_BIN_CACHE_DIR": str(cache_dir),
                "RATCHET_RELEASE_BASE_URL": base_url,
            }
        )
        res = _run_hook(["--resolve"], env=env)
        assert res.returncode == 0, res.stderr
        resolved = Path(res.stdout.strip())
        assert resolved == cache_dir / version / target / "ratchet"
        assert resolved != stale_bin
        ver = subprocess.run(  # noqa: S603 # -- verified downloaded binary
            [str(resolved), "version", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        assert json.loads(ver.stdout)["version"] == version

        offline_env = _clean_env(
            {
                "PATH": str(clean_path),
                "RATCHET_BIN": "",
                "RATCHET_BIN_CACHE_DIR": str(tmp_path / "offline-cache"),
                "RATCHET_RELEASE_BASE_URL": base_url,
                "RATCHET_OFFLINE": "1",
            }
        )
        offline_res = _run_hook(["--resolve"], env=offline_env)
        assert offline_res.returncode == 0, offline_res.stderr
        assert Path(offline_res.stdout.strip()) == stale_bin


def test_hook_sh_passes_shellcheck_when_installed() -> None:
    shellcheck = shutil.which("shellcheck")
    if shellcheck is None:
        pytest.skip("shellcheck not installed")
    done = subprocess.run(  # noqa: S603 # -- fixed shellcheck invocation
        [shellcheck, str(HOOK_SH)],
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stdout + done.stderr


def test_stale_download_lock_recovers_and_cargo_fallback_stages_binary(
    ratchet_bin: Path, tmp_path: Path
) -> None:
    target = _current_target()
    if target is None:
        pytest.skip("unsupported platform")
    version = json.loads((ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))[
        "version"
    ]
    clean_path = _stage_clean_path(tmp_path)
    fake_cargo = clean_path / "cargo"
    target_dir = tmp_path / "cargo-target"
    fake_cargo.write_text(
        "#!/bin/sh\n"
        'mkdir -p "$CARGO_TARGET_DIR/release"\n'
        f'cp "{ratchet_bin}" "$CARGO_TARGET_DIR/release/ratchet"\n'
        'chmod 0755 "$CARGO_TARGET_DIR/release/ratchet"\n',
        encoding="utf-8",
    )
    fake_cargo.chmod(0o755)

    cache_dir = tmp_path / "cache"
    cache_bin = cache_dir / version / target / "ratchet"
    stale_lock = Path(f"{cache_bin}.lock")
    stale_lock.mkdir(parents=True)
    (stale_lock / "pid").write_text("99999999\n", encoding="utf-8")

    env = _clean_env(
        {
            "PATH": str(clean_path),
            "RATCHET_BIN": "",
            "RATCHET_BIN_CACHE_DIR": str(cache_dir),
            "RATCHET_OFFLINE": "1",
            "CARGO_TARGET_DIR": str(target_dir),
        }
    )
    res = _run_hook(["--resolve"], env=env)
    assert res.returncode == 0, res.stderr
    assert Path(res.stdout.strip()) == cache_bin
    assert cache_bin.is_file()
    assert not stale_lock.exists()


def test_opencode_and_pi_adapters_enforce_guards_and_pass_plugin_root(
    ratchet_bin: Path, tmp_path: Path
) -> None:
    node = shutil.which("node")
    if node is None:
        pytest.skip("node not installed")
    repo = repos.repository(
        tmp_path / "repo",
        {
            "AGENTS.md": "Follow ratchet:method\n",
            "docs/process/binding.md": "# Binding\n",
            "justfile": "check:\n    true\n",
            "guards/manifest.toml": (
                '[[group]]\nname = "build"\nreason = "locked"\n'
                'edit = "deny"\npaths = ["justfile"]\n'
            ),
        },
    )
    repos.branch(repo, "feat/demo")
    stub_bin = tmp_path / "stub-bin"
    stub_bin.mkdir()
    fake_gh = stub_bin / "gh"
    fake_gh.write_text("#!/bin/sh\nprintf '[]\\n'\n", encoding="utf-8")
    fake_gh.chmod(0o755)
    env_probe = tmp_path / "probe-bin.sh"
    env_log = tmp_path / "plugin-root.txt"
    env_probe.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$RATCHET_PLUGIN_ROOT" >> "{env_log}"\n'
        f'exec "{ratchet_bin}" "$@"\n',
        encoding="utf-8",
    )
    env_probe.chmod(0o755)

    driver = tmp_path / "driver.mjs"
    opencode_url = (ROOT / "adapters/opencode/ratchet-guard.ts").as_uri()
    pi_url = (ROOT / "adapters/pi/ratchet-guard.ts").as_uri()
    driver.write_text(
        "\n".join(
            [
                f'import {{ RatchetGuard }} from "{opencode_url}";',
                f'import piInit from "{pi_url}";',
                "const repo = process.argv[2];",
                "const prompts = [];",
                "const oc = await RatchetGuard({",
                "  directory: repo,",
                "  client: { session: { promptAsync: async (p) => { prompts.push(p); } } },",
                "});",
                "const sys = { system: [] };",
                'await oc["experimental.chat.system.transform"]({}, sys);',
                "if (sys.system.length !== 1) throw new Error('missing opencode banner');",
                'await oc["tool.execute.before"](',
                '  { tool: "read", callID: "r1" },',
                '  { args: { filePath: "justfile" } },',
                ");",
                "let multieditBlocked = false;",
                "try {",
                "  const mEdits = [{ oldString: 'a', newString: 'b' }];",
                "  const mArgs = { filePath: 'justfile', edits: mEdits };",
                '  await oc["tool.execute.before"](',
                '    { tool: "multiedit", callID: "m1" },',
                "    { args: mArgs },",
                "  );",
                "} catch (err) {",
                "  multieditBlocked = String(err).includes('[ratchet:');",
                "}",
                "if (!multieditBlocked) throw new Error('opencode multiedit fail-open');",
                "let patchBlocked = false;",
                "const diff = '--- a/justfile\\n+++ b/justfile\\n@@ -1 +1 @@\\n-a\\n+b\\n';",
                "try {",
                '  await oc["tool.execute.before"](',
                '    { tool: "apply_patch", callID: "p1" },',
                "    { args: { patch: diff } },",
                "  );",
                "} catch (err) {",
                "  patchBlocked = String(err).includes('[ratchet:');",
                "}",
                "if (!patchBlocked) throw new Error('opencode apply_patch fail-open');",
                "let unmappedBlocked = false;",
                "try {",
                '  await oc["tool.execute.before"](',
                '    { tool: "mystery_write" },',
                "    { args: { foo: 1 } },",
                "  );",
                "} catch {",
                "  unmappedBlocked = true;",
                "}",
                "if (!unmappedBlocked) throw new Error('opencode unmapped tool fail-open');",
                'const ghArgs = { command: "gh pr create --fill" };',
                'await oc["tool.execute.before"](',
                '  { tool: "bash", sessionID: "s1", callID: "b1" },',
                "  { args: ghArgs },",
                ");",
                'await oc["tool.execute.after"](',
                '  { tool: "bash", sessionID: "s1", callID: "b1" },',
                "  { metadata: { exit: 0 } },",
                ");",
                "await oc.event({",
                '  event: { type: "session.idle", properties: { sessionID: "s1" } },',
                "});",
                "if (prompts.length !== 1) throw new Error('opencode stop ci-watch missed');",
                "const handlers = new Map();",
                "piInit({ on: (ev, fn) => handlers.set(ev, fn) });",
                "const sessionManager = { getSessionId: () => 'pi-s1' };",
                "const ctx = { cwd: repo, hasUI: false, sessionManager };",
                'const startFn = handlers.get("before_agent_start");',
                'const startOut = await startFn({ systemPrompt: "base" }, ctx);',
                "if (!startOut?.systemPrompt?.includes('The stance')) {",
                "  throw new Error('missing pi session banner');",
                "}",
                'const piCall = handlers.get("tool_call");',
                "const piInput = {",
                '  path: "justfile",',
                '  edits: [{ oldText: "true", newText: "false" }],',
                "};",
                'const piDenied = await piCall({ toolName: "multiedit", input: piInput }, ctx);',
                "if (!piDenied?.block) throw new Error('pi multiedit fail-open');",
                'const piRes = handlers.get("tool_result");',
                "await piRes(",
                '  { toolName: "bash", input: ghArgs, details: { exitCode: 0 } },',
                "  ctx,",
                ");",
                'const settleFn = handlers.get("agent_before_settle");',
                'const settle = await settleFn({ outcome: "completed", entries: [] }, ctx);',
                "if (!settle?.continue) throw new Error('pi settle ci-watch missed');",
            ]
        ),
        encoding="utf-8",
    )
    base_path = os.environ.get("PATH", "/usr/bin:/bin")
    done = subprocess.run(  # noqa: S603 # -- fixed node adapter harness
        [node, "--no-warnings", str(driver), str(repo)],
        env=_clean_env(
            {
                "PATH": f"{stub_bin}:{base_path}",
                "RATCHET_BIN": str(env_probe),
                "RATCHET_PLUGIN_ROOT": "",
            }
        ),
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stdout + done.stderr
    logged_roots = [line for line in env_log.read_text(encoding="utf-8").splitlines() if line]
    assert logged_roots
    assert all(Path(item) == ROOT for item in logged_roots)
