from __future__ import annotations

import asyncio
import contextlib
import inspect
import json
import os
import re
import shutil
import subprocess
import tempfile
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from collections.abc import Awaitable, Callable

STREAM_LIMIT = 16 * 1024 * 1024
TERMINATE_GRACE = 2.0
EFFORT_TO_MODEL = {
    "low": "flash",
    "medium": "inherit",
    "high": "pro",
    "xhigh": "pro",
    "max": "pro",
}

HOST_JS = r"""
const fs = require('node:fs')
const readline = require('node:readline')
const pipelinePath = process.argv[1]
const source = fs.readFileSync(pipelinePath, 'utf8').replace(/^export\s+/gm, '')
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor
const send = obj => process.stdout.write(JSON.stringify(obj) + '\n')
const pending = new Map()
let nextId = 1
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
let started = false
rl.on('line', line => {
  if (!line.trim()) return
  const msg = JSON.parse(line)
  if (msg.op === 'start' && !started) {
    started = true
    const phase = name => send({ op: 'phase', name: String(name) })
    const log = (...parts) => send({ op: 'log', line: parts.map(String).join(' ') })
    const checkpoint = data => send({ op: 'checkpoint', data })
    const agent = (prompt, options = {}) => new Promise((resolve, reject) => {
      const id = nextId++
      pending.set(id, { resolve, reject })
      send({
        op: 'agent',
        id,
        prompt: String(prompt),
        label: options && options.label ? String(options.label) : '',
        phase: options && options.phase ? String(options.phase) : null,
        effort: options && options.effort ? String(options.effort) : null,
        schema: options && options.schema ? options.schema : { type: 'string' },
      })
    })
    const fn = new AsyncFunction('args', 'agent', 'phase', 'log', 'checkpoint', source)
    Promise.resolve(fn(msg.args, agent, phase, log, checkpoint)).then(
      result => { send({ op: 'done', result }); rl.close() },
      error => {
        const message = error && error.stack ? error.stack : String(error)
        send({ op: 'error', message })
        rl.close()
        process.exitCode = 1
      },
    )
    return
  }
  if (msg.op === 'reply') {
    const slot = pending.get(msg.id)
    if (!slot) return
    pending.delete(msg.id)
    if (msg.ok) slot.resolve(msg.result)
    else slot.reject(new Error(msg.error || 'agent failed'))
  }
})
"""


def _blocked(check: str, detail: str, produce: str) -> dict[str, Any]:
    return {
        "verdict": "blocked",
        "criticFindingsByRound": [],
        "unresolvedBlockingFindings": [],
        "reviewIssues": [],
        "reviewIssuesByRound": [],
        "preflight": {
            "ok": False,
            "failures": [{"check": check, "detail": detail, "produce": produce}],
        },
        "requiredByOrchestrator": [produce],
    }


def resolve_pipeline_js(
    workflow_args: object,
    *,
    script_path: str | Path | None = None,
) -> Path | None:
    candidates: list[Path] = []
    if script_path is not None:
        candidates.append(Path(script_path).resolve().with_name("pipeline.js"))
    for env_name in ("CLAUDE_PLUGIN_ROOT", "RATCHET_PLUGIN"):
        value = os.environ.get(env_name, "").strip()
        if value:
            candidates.append(Path(value).resolve() / "workflows/pipeline.js")
    candidates.append(Path.home() / ".gemini/config/plugins/ratchet/workflows/pipeline.js")
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def resolve_ratchet_bin(workflow_args: object, js_path: Path) -> str | None:
    if isinstance(workflow_args, dict):
        given = workflow_args.get("ratchetBin")
        if isinstance(given, str) and given.strip():
            path = Path(given.strip())
            if path.is_file():
                return str(path)
    env_bin = os.environ.get("RATCHET_BIN", "").strip()
    if env_bin and Path(env_bin).is_file():
        return env_bin
    hook = js_path.resolve().parents[1] / "hooks/ratchet-hook.sh"
    if hook.is_file():
        res = subprocess.run(
            [str(hook), "--resolve"],
            capture_output=True,
            text=True,
            check=False,
        )
        resolved = res.stdout.strip()
        if res.returncode == 0 and resolved and Path(resolved).is_file():
            return resolved
    return shutil.which("ratchet")


async def run_holdout_verify_direct(
    workflow_args: dict[str, Any],
    *,
    js_path: Path,
) -> dict[str, Any]:
    ratchet_bin = resolve_ratchet_bin(workflow_args, js_path)
    if not ratchet_bin:
        return {
            "ok": False,
            "slug": "",
            "verified": [],
            "mismatches": [],
            "output": "compiled ratchet binary not found",
        }
    root = str(workflow_args.get("root") or ".").strip() or "."
    argv = [ratchet_bin, "quality", "holdout", "verify", "--root", root, "--json"]
    proc = await asyncio.create_subprocess_exec(
        *argv,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        stdout_bytes, stderr_bytes = await proc.communicate()
    except BaseException:
        await _terminate_proc(proc, force=True)
        raise
    stdout_text = stdout_bytes.decode("utf-8", "replace")
    stderr_text = stderr_bytes.decode("utf-8", "replace")
    combined = (stdout_text + ("\n" if stdout_text and stderr_text else "") + stderr_text).strip()
    try:
        parsed: object = json.loads(stdout_text)
    except ValueError:
        return {
            "ok": False,
            "slug": "",
            "verified": [],
            "mismatches": [],
            "output": combined or f"holdout verify exited {proc.returncode} without JSON output",
        }
    if not isinstance(parsed, dict):
        return {"ok": False, "slug": "", "verified": [], "mismatches": [], "output": combined}
    return {
        "ok": parsed.get("ok") is True,
        "slug": str(parsed.get("slug") or ""),
        "verified": parsed.get("verified") if isinstance(parsed.get("verified"), list) else [],
        "mismatches": parsed.get("mismatches") if isinstance(parsed.get("mismatches"), list) else [],
        "output": combined,
    }


CHECKPOINT_SCHEMA = 1
CHECKPOINT_NON_KEY = re.compile(r"[^A-Za-z0-9._-]+")


def _checkpoint_path(root: Path, ref: str) -> Path:
    cleaned = ref.strip().lstrip("#").removesuffix(".md")
    key = CHECKPOINT_NON_KEY.sub("-", cleaned).strip(".-") or "ticket"
    return root / ".ratchet" / "runs" / f"{key}.json"


def _load_checkpoint(root: Path, ref: str) -> dict[str, Any] | None:
    path = _checkpoint_path(root, ref)
    try:
        data: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(data, dict) or data.get("schema") != CHECKPOINT_SCHEMA:
        return None
    return data


def _save_checkpoint(root: Path, ref: str, data: dict[str, Any]) -> Path:
    path = _checkpoint_path(root, ref)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        **data,
        "schema": CHECKPOINT_SCHEMA,
        "ref": ref,
        "updatedAt": datetime.now(tz=UTC).isoformat(timespec="seconds"),
    }
    text = json.dumps(payload, indent=2, sort_keys=True) + "\n"
    fd, tmp_name = tempfile.mkstemp(dir=path.parent, prefix=".cp-")
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
        tmp_path.replace(path)
    except BaseException:
        with contextlib.suppress(OSError):
            tmp_path.unlink()
        raise
    return path


def load_worker_preamble(
    js_path: Path,
    *,
    root: Path | None = None,
    workflow_args: object = None,
) -> str:
    if isinstance(workflow_args, dict):
        for container in (
            workflow_args.get("rejudge"),
            workflow_args.get("ciFix"),
            workflow_args,
        ):
            if isinstance(container, dict):
                raw = container.get("workerPreamble")
                if isinstance(raw, str) and raw.strip():
                    return raw.strip()
    ratchet_bin = resolve_ratchet_bin(workflow_args, js_path)
    if not ratchet_bin:
        return ""
    argv = [ratchet_bin, "companions", "--preamble"]
    if root is not None:
        argv.extend(["--root", str(root)])
    res = subprocess.run(argv, capture_output=True, text=True, check=False)
    return res.stdout.strip() if res.returncode == 0 else ""


def _compose_prompt(prompt: str, *, worker_preamble: str, stance_text: str) -> str:
    body = prompt
    if worker_preamble:
        if body.startswith(f"{worker_preamble}\n\n"):
            body = body[len(worker_preamble) + 2 :]
        elif body.startswith(f"{worker_preamble}\n"):
            body = body[len(worker_preamble) + 1 :]
    if stance_text and STANCE_HEADING not in body:
        body = f"{stance_text}\n\n{body}"
    if worker_preamble and not (body.startswith(f"{worker_preamble}\n") or body == worker_preamble):
        return f"{worker_preamble}\n\n{body}"
    return body


STANCE_HEADING = "## The stance"
METHOD_SKILL = Path("skills/method/SKILL.md")


def load_stance(js_path: Path) -> str:
    skill = js_path.resolve().parents[1] / METHOD_SKILL
    if not skill.is_file():
        return ""
    text = skill.read_text(encoding="utf-8", errors="replace")
    start = text.find(STANCE_HEADING)
    if start < 0:
        return ""
    body = text[start:]
    end = body.find("\n## ", len(STANCE_HEADING))
    return (body if end < 0 else body[:end]).strip()


async def _terminate_proc(proc: asyncio.subprocess.Process, *, force: bool) -> None:
    if proc.returncode is not None:
        return
    if force:
        with contextlib.suppress(ProcessLookupError):
            proc.terminate()
    try:
        await asyncio.wait_for(proc.wait(), timeout=TERMINATE_GRACE)
    except TimeoutError:
        with contextlib.suppress(ProcessLookupError):
            proc.kill()
        await proc.wait()


def _preflight_error(detail: str, produce: str) -> dict[str, Any]:
    return {
        "ok": False,
        "number": None,
        "title": "",
        "slug": "",
        "branch": "",
        "base": "",
        "label": "",
        "critic": True,
        "critic_reason": "",
        "parent": None,
        "deployed": True,
        "flag": {"form": "unasked", "key": None},
        "companions": None,
        "worker_preamble": "",
        "role_skills": None,
        "failures": [{"check": "script", "detail": detail, "produce": produce}],
        "output": detail,
    }


def _normalize_preflight(parsed: dict[str, Any], combined: str) -> dict[str, Any]:
    flag = parsed.get("flag")
    normalized_flag = (
        {"form": str(flag.get("form", "unasked")), "key": flag.get("key")}
        if isinstance(flag, dict)
        else {"form": "unasked", "key": None}
    )
    companions = parsed.get("companions")
    worker_preamble = parsed.get("worker_preamble")
    role_skills = parsed.get("role_skills")
    return {
        "ok": bool(parsed.get("ok")),
        "number": parsed.get("number"),
        "title": str(parsed.get("title") or ""),
        "slug": str(parsed.get("slug") or ""),
        "branch": str(parsed.get("branch") or ""),
        "base": str(parsed.get("base") or ""),
        "label": str(parsed.get("label") or ""),
        "critic": bool(parsed.get("critic", True)),
        "critic_reason": str(parsed.get("critic_reason") or ""),
        "parent": parsed.get("parent"),
        "deployed": bool(parsed.get("deployed", True)),
        "flag": normalized_flag,
        "companions": companions if isinstance(companions, dict) else None,
        "worker_preamble": worker_preamble.strip() if isinstance(worker_preamble, str) else "",
        "role_skills": role_skills if isinstance(role_skills, dict) else None,
        "failures": parsed.get("failures") if isinstance(parsed.get("failures"), list) else [],
        "output": combined,
    }


async def run_preflight_direct(
    workflow_args: dict[str, Any],
    *,
    js_path: Path,
) -> dict[str, Any]:
    ratchet_bin = resolve_ratchet_bin(workflow_args, js_path)
    if not ratchet_bin:
        return _preflight_error(
            "compiled ratchet binary not found",
            "install the compiled ratchet CLI binary (or run hooks/ratchet-hook.sh --resolve)",
        )
    ref = str(workflow_args.get("ref") or "").strip()
    root = str(workflow_args.get("root") or ".").strip() or "."
    argv = [ratchet_bin, "feature-preflight", ref, "--root", root]
    base = workflow_args.get("base")
    if isinstance(base, str) and base.strip():
        argv.extend(["--base", base.strip()])
    branch = workflow_args.get("branch")
    if isinstance(branch, str) and branch.strip():
        argv.extend(["--branch", branch.strip()])
    proc = await asyncio.create_subprocess_exec(
        *argv,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        stdout_bytes, stderr_bytes = await proc.communicate()
    except BaseException:
        await _terminate_proc(proc, force=True)
        raise
    stdout_text = stdout_bytes.decode("utf-8", "replace")
    stderr_text = stderr_bytes.decode("utf-8", "replace")
    combined = (stdout_text + ("\n" if stdout_text and stderr_text else "") + stderr_text).strip()
    try:
        parsed: object = json.loads(stdout_text)
    except ValueError:
        return _preflight_error(
            combined or f"preflight exited {proc.returncode} without JSON output",
            "the pipeline built a wrong preflight command; report this command line and its"
            " output against the ratchet plugin",
        )
    if not isinstance(parsed, dict):
        return _preflight_error(
            combined,
            "the pipeline built a wrong preflight command; report this command line and its"
            " output against the ratchet plugin",
        )
    return _normalize_preflight(parsed, combined)


def _agent_kwargs(
    agent: Callable[..., Awaitable[Any]],
    *,
    schema: object,
    role: str | None,
    phase_name: str | None,
    effort: str | None,
) -> dict[str, Any]:
    kwargs: dict[str, Any] = {"schema": schema, "role": role}
    try:
        params = inspect.signature(agent).parameters
    except (TypeError, ValueError):
        return kwargs
    has_varkw = any(p.kind is inspect.Parameter.VAR_KEYWORD for p in params.values())
    if phase_name and ("phase" in params or has_varkw):
        kwargs["phase"] = phase_name
    if effort:
        if "effort" in params or has_varkw:
            kwargs["effort"] = effort
        model = EFFORT_TO_MODEL.get(effort)
        if model and ("model" in params or has_varkw):
            kwargs["model"] = model
    return kwargs


async def run_pipeline(
    workflow_args: object,
    *,
    agent: Callable[..., Awaitable[Any]],
    phase: Callable[[str], Any],
    log: Callable[..., Any],
    script_path: str | Path | None = None,
    pipeline_js: str | Path | None = None,
    node_bin: str | None = None,
    inject_stance: bool = True,
    direct_preflight: bool = True,
    preflight_runner: Callable[..., Awaitable[dict[str, Any]]] | None = None,
    direct_holdout_verify: bool = True,
    holdout_verify_runner: Callable[..., Awaitable[dict[str, Any]]] | None = None,
    resume: bool = False,
) -> Any:
    js_path = (
        Path(pipeline_js)
        if pipeline_js is not None
        else resolve_pipeline_js(workflow_args, script_path=script_path)
    )
    if js_path is None or not js_path.is_file():
        return _blocked(
            "workflow",
            "workflows/pipeline.js could not be located beside workflows/pipeline.py",
            "Install the Ratchet plugin cleanly and pass preflight or CLAUDE_PLUGIN_ROOT",
        )
    node = node_bin if node_bin is not None else shutil.which("node")
    if not node:
        return _blocked(
            "runtime",
            "node executable was not found on PATH",
            "Install Node 20+ on PATH so workflows/pipeline.py can execute workflows/pipeline.js",
        )
    args_dict = dict(workflow_args) if isinstance(workflow_args, dict) else workflow_args
    cp_root = (
        Path(str(args_dict["root"])).resolve()
        if isinstance(args_dict, dict)
        and isinstance(args_dict.get("root"), str)
        and args_dict["root"]
        else None
    )
    cp_ref = (
        str(args_dict.get("ref") or "").strip()
        if isinstance(args_dict, dict)
        else (args_dict.strip() if isinstance(args_dict, str) else "")
    )
    want_resume = resume or (isinstance(args_dict, dict) and args_dict.get("resume") is True)
    if isinstance(args_dict, dict) and want_resume:
        args_dict["resume"] = True
        if cp_root is not None and cp_ref and "checkpoint" not in args_dict:
            loaded = _load_checkpoint(cp_root, cp_ref)
            if loaded is not None:
                args_dict["checkpoint"] = loaded

    stance_text = load_stance(js_path) if inject_stance else ""
    preamble_text = load_worker_preamble(js_path, root=cp_root, workflow_args=args_dict)

    proc = await asyncio.create_subprocess_exec(
        node,
        "--no-warnings",
        "-e",
        HOST_JS,
        str(js_path),
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
        limit=STREAM_LIMIT,
    )
    assert proc.stdin is not None
    assert proc.stdout is not None
    assert proc.stderr is not None
    write_lock = asyncio.Lock()
    tasks: set[asyncio.Task[None]] = set()

    async def send(payload: dict[str, Any]) -> None:
        raw = (json.dumps(payload) + "\n").encode("utf-8")
        async with write_lock:
            proc.stdin.write(raw)
            await proc.stdin.drain()

    current_phase: str | None = None

    def set_phase(name: str) -> None:
        nonlocal current_phase
        if name and name != current_phase:
            current_phase = name
            phase(name)

    async def handle_agent(msg: dict[str, Any]) -> None:
        nonlocal preamble_text
        req_id = msg["id"]
        label = msg["label"] or None
        msg_phase = msg.get("phase")
        msg_effort = msg.get("effort")
        if isinstance(msg_phase, str) and msg_phase:
            set_phase(msg_phase)
        try:
            if direct_preflight and label == "preflight" and isinstance(args_dict, dict):
                runner = preflight_runner or run_preflight_direct
                answer = await runner(args_dict, js_path=js_path)
                if isinstance(answer, dict):
                    pf_preamble = answer.get("worker_preamble")
                    if isinstance(pf_preamble, str) and pf_preamble.strip():
                        preamble_text = pf_preamble.strip()
                await send({"op": "reply", "id": req_id, "ok": True, "result": answer})
                return
            if direct_holdout_verify and label == "holdout-verify" and isinstance(args_dict, dict):
                v_runner = holdout_verify_runner or run_holdout_verify_direct
                answer = await v_runner(args_dict, js_path=js_path)
                await send({"op": "reply", "id": req_id, "ok": True, "result": answer})
                return
            prompt = _compose_prompt(
                msg["prompt"],
                worker_preamble=preamble_text,
                stance_text=stance_text,
            )
            call_kwargs = _agent_kwargs(
                agent,
                schema=msg["schema"],
                role=label,
                phase_name=msg_phase if isinstance(msg_phase, str) else None,
                effort=msg_effort if isinstance(msg_effort, str) else None,
            )
            answer = await agent(prompt, **call_kwargs)
            await send({"op": "reply", "id": req_id, "ok": True, "result": answer})
        except Exception as exc:
            await send({"op": "reply", "id": req_id, "ok": False, "error": str(exc)})

    await send({"op": "start", "args": args_dict})
    result: Any = None
    done = False
    error_message = ""
    stderr_bytes = b""
    try:
        while raw_line := await proc.stdout.readline():
            line = raw_line.decode("utf-8").strip()
            if not line:
                continue
            msg = json.loads(line)
            op = msg.get("op")
            if op == "phase":
                set_phase(str(msg["name"]))
            elif op == "log":
                log(msg["line"])
            elif op == "checkpoint":
                data = msg.get("data")
                if cp_root is not None and cp_ref and isinstance(data, dict):
                    _save_checkpoint(cp_root, cp_ref, data)
            elif op == "agent":
                task = asyncio.create_task(handle_agent(msg))
                tasks.add(task)
                task.add_done_callback(tasks.discard)
            elif op == "done":
                result = msg.get("result")
                done = True
                break
            elif op == "error":
                error_message = str(msg.get("message") or "pipeline error")
                break
    finally:
        for task in list(tasks):
            task.cancel()
        if tasks:
            await asyncio.gather(*tasks, return_exceptions=True)
        with contextlib.suppress(Exception):
            proc.stdin.close()
        await _terminate_proc(proc, force=not (done or error_message))
        with contextlib.suppress(Exception):
            stderr_bytes = await proc.stderr.read()

    if error_message:
        raise RuntimeError(error_message)
    if not done:
        stderr_text = stderr_bytes.decode("utf-8", "replace").strip()
        raise RuntimeError(
            f"pipeline host exited ({proc.returncode}) before returning a result"
            + (f": {stderr_text}" if stderr_text else "")
        )
    return result


if "agent" in globals() and "args" in globals():
    _result = await run_pipeline(  # noqa: F821, PLE1142
        args,  # noqa: F821
        agent=agent,  # noqa: F821
        phase=phase,  # noqa: F821
        log=log,  # noqa: F821
        script_path=globals().get("__file__"),
    )
    print(json.dumps(_result))
