from __future__ import annotations

import ast
import asyncio
import io
import json
import time
from contextlib import redirect_stdout
from pathlib import Path
from typing import Any

import pytest

import run_checkpoint
from tests.repos import branch, commit, repository, write
from tests.test_pipeline import (
    CHECKED,
    IMPLEMENTED,
    PREFLIGHT,
    REJUDGE,
    REVIEW,
    SPECIFIED,
    _run,
)

PIPELINE_PY = Path(__file__).resolve().parents[2] / "workflows/pipeline.py"
PIPELINE_JS = Path(__file__).resolve().parents[2] / "workflows/pipeline.js"


def load_pipeline_module() -> dict[str, Any]:
    source = PIPELINE_PY.read_text(encoding="utf-8")
    code = compile(source, str(PIPELINE_PY), "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT)
    namespace: dict[str, Any] = {"__file__": str(PIPELINE_PY)}
    coro = eval(code, namespace)  # noqa: S307 # -- executing the plugin's own workflow script
    if asyncio.iscoroutine(coro):
        asyncio.run(coro)
    return namespace


def exec_top_level(
    args: object,
    answers: dict[str, Any],
    *,
    script_path: Path = PIPELINE_PY,
) -> dict[str, Any]:
    source = script_path.read_text(encoding="utf-8")
    code = compile(source, str(script_path), "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT)
    labels: list[str] = []
    prompts: dict[str, str] = {}
    schemas: dict[str, Any] = {}
    phases: list[str] = []
    logs: list[str] = []

    async def fake_agent(
        prompt: str,
        *,
        schema: object = None,
        role: str | None = None,
    ) -> object:
        label = role or ""
        labels.append(label)
        prompts[label] = prompt
        schemas[label] = schema
        return answers.get(label)

    namespace: dict[str, Any] = {
        "__file__": str(script_path),
        "args": args,
        "agent": fake_agent,
        "phase": phases.append,
        "log": lambda *parts: logs.append(" ".join(map(str, parts))),
    }
    captured = io.StringIO()
    with redirect_stdout(captured):
        coro = eval(code, namespace)  # noqa: S307 # -- executing the plugin's own workflow script
        asyncio.run(coro)
    result = json.loads(captured.getvalue().strip())
    return {
        "result": result,
        "labels": labels,
        "prompts": prompts,
        "schemas": schemas,
        "phases": phases,
        "logs": logs,
    }


def test_pipeline_py_compiles_with_top_level_await() -> None:
    source = PIPELINE_PY.read_text(encoding="utf-8")
    compile(source, str(PIPELINE_PY), "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT)


def test_pipeline_py_matches_pipeline_js_on_blocked_and_unfit_args() -> None:
    for bad_args in ({}, {"ref": "-bad", "branch": "feature/1"}):
        js_out = _run(bad_args)
        py_out = exec_top_level(bad_args, {})
        assert py_out["result"] == js_out["result"]
        assert py_out["labels"] == js_out["labels"] == []


def test_pipeline_py_matches_pipeline_js_on_full_feature_and_rejudge() -> None:
    workflow_args = {"ref": "4", "branch": "feature/4-thing", "base": "main"}
    spec = {
        "slug": "thing",
        "specPath": "docs/features/thing/spec.md",
        "namedGates": [],
        "testFiles": ["tests/test_thing.py"],
        "layersTouched": [],
        "openQuestions": [],
        "assumptions": [],
        "dependencies": [],
        "guardEdits": [],
        "failingForRightReason": True,
        "failures": [{"testFile": "tests/test_thing.py", "content": "AssertionError"}],
        "checkOutput": "tier0: green",
    }
    answers: dict[str, Any] = {
        "preflight": {**PREFLIGHT, "critic": False, "criticReason": "young"},
        "spec": spec,
        "ticket-check": CHECKED,
        "implement": IMPLEMENTED,
        "review": REVIEW,
    }
    js_out = _run(workflow_args, **answers)
    ns = load_pipeline_module()
    labels: list[str] = []
    prompts: dict[str, str] = {}
    schemas: dict[str, Any] = {}
    phases: list[str] = []
    logs: list[str] = []

    async def capture_agent(
        prompt: str, *, schema: object = None, role: str | None = None
    ) -> object:
        label = role or ""
        labels.append(label)
        prompts[label] = prompt
        schemas[label] = schema
        return answers.get(label)

    py_result = asyncio.run(
        ns["run_pipeline"](
            workflow_args,
            agent=capture_agent,
            phase=phases.append,
            log=lambda *parts: logs.append(" ".join(map(str, parts))),
            pipeline_js=PIPELINE_JS,
            direct_preflight=False,
        )
    )
    assert py_result == js_out["result"]
    assert py_result["verdict"] == "approve"
    assert labels == js_out["labels"]
    expected_stance = ns["load_stance"](PIPELINE_JS)
    assert expected_stance.startswith("## The stance")
    assert "critical rationalist" in expected_stance
    for label, js_prompt in js_out["prompts"].items():
        py_prompt = prompts[label]
        assert py_prompt.startswith(f"{expected_stance}\n\n")
        assert py_prompt.removeprefix(f"{expected_stance}\n\n") == js_prompt
    assert schemas == js_out["schemas"]
    assert logs == js_out["logs"]
    assert "Preflight" in phases
    assert "Review" in phases

    no_stance_prompts: dict[str, str] = {}

    async def capture_no_stance(
        prompt: str, *, schema: object = None, role: str | None = None
    ) -> object:
        assert schema is not None
        no_stance_prompts[role or ""] = prompt
        return answers.get(role or "")

    asyncio.run(
        ns["run_pipeline"](
            workflow_args,
            agent=capture_no_stance,
            phase=lambda _name: None,
            log=lambda *_parts: None,
            pipeline_js=PIPELINE_JS,
            inject_stance=False,
            direct_preflight=False,
        )
    )
    assert no_stance_prompts == js_out["prompts"]

    rejudge_args = {"ref": "4", "branch": "feature/4-expiry", "rejudge": {**REJUDGE}}
    rejudge_answers: dict[str, Any] = {"review-again": REVIEW}
    assert (
        exec_top_level(rejudge_args, rejudge_answers)["result"]
        == _run(rejudge_args, **rejudge_answers)["result"]
    )


def test_pipeline_py_runs_preflight_directly_with_zero_llm_calls(tmp_path: Path) -> None:
    ticket_rel = ".scratch/demo/issues/01-demo.md"
    ticket_body = (
        "# 1: Demo feature\n\n"
        "Status: ready-for-agent\n\n"
        "## Conjecture\n\n"
        "Adding a deterministic preflight removes an LLM round trip while preserving checks.\n\n"
        "## Acceptance criteria\n\n"
        "- [ ] It works.\n"
    )
    repo = repository(tmp_path, {ticket_rel: ticket_body})
    branch(repo, "feature/1-demo-feature")
    write(repo, "README.md", "ok\n")
    commit(repo, "docs: seed")

    workflow_args = {
        "ref": ticket_rel,
        "root": str(repo),
        "base": "main",
        "branch": "feature/1-demo-feature",
        "preflight": str(PIPELINE_JS.parents[1] / "scripts/feature_preflight.py"),
    }
    answers: dict[str, Any] = {
        "spec": {**SPECIFIED, "slug": "demo-feature"},
        "ticket-check": CHECKED,
        "implement": IMPLEMENTED,
        "review": REVIEW,
    }
    started = time.monotonic()
    py_out = exec_top_level(workflow_args, answers)
    elapsed = time.monotonic() - started
    assert py_out["result"]["verdict"] == "approve"
    assert "preflight" not in py_out["labels"]
    assert py_out["labels"] == ["spec", "ticket-check", "implement", "review"]
    assert elapsed < 5.0
    saved = run_checkpoint.load(repo, ticket_rel)
    assert saved is not None
    assert saved["stage"] == "done"


def test_pipeline_py_honors_effort_phase_resume_and_terminates_on_cancel(tmp_path: Path) -> None:
    ns = load_pipeline_module()
    seen_calls: list[dict[str, Any]] = []
    seen_phases: list[str] = []

    effort_js = tmp_path / "effort.js"
    effort_js.write_text(
        "const a = await agent('hello', {\n"
        "  label: 'probe', phase: 'Inspect', effort: 'low', schema: { type: 'string' },\n"
        "})\n"
        "const b = await agent('deep', {\n"
        "  label: 'deep', phase: 'Deep', effort: 'high', schema: { type: 'string' },\n"
        "})\n"
        "return { a, b }\n",
        encoding="utf-8",
    )

    async def aware_agent(prompt: str, **kwargs: object) -> str:
        seen_calls.append({"prompt": prompt, **kwargs})
        return f"{kwargs.get('role')}:{kwargs.get('effort')}:{kwargs.get('model')}"

    out = asyncio.run(
        ns["run_pipeline"](
            {},
            agent=aware_agent,
            phase=seen_phases.append,
            log=lambda *_: None,
            pipeline_js=effort_js,
            inject_stance=False,
        )
    )
    assert out == {"a": "probe:low:flash", "b": "deep:high:pro"}
    assert seen_phases == ["Inspect", "Deep"]
    assert seen_calls[0]["phase"] == "Inspect"
    assert seen_calls[1]["model"] == "pro"

    hanging_js = tmp_path / "hang.js"
    hanging_js.write_text(
        "await agent('wait forever', { label: 'stuck', schema: { type: 'string' } })\n"
        "return { ok: true }\n",
        encoding="utf-8",
    )

    async def cancel_mid_run() -> None:
        started = asyncio.Event()

        async def slow_agent(prompt: str, *, schema: object = None, role: str | None = None) -> str:
            del prompt, schema, role
            started.set()
            await asyncio.sleep(60)
            return "never"

        task = asyncio.create_task(
            ns["run_pipeline"](
                {},
                agent=slow_agent,
                phase=lambda _: None,
                log=lambda *_: None,
                pipeline_js=hanging_js,
                inject_stance=False,
            )
        )
        await started.wait()
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task

    asyncio.run(cancel_mid_run())

    missing_preflight = asyncio.run(
        ns["run_preflight_direct"](
            {"ref": "4", "root": str(tmp_path), "preflight": str(tmp_path / "missing.py")},
            js_path=PIPELINE_JS,
        )
    )
    assert missing_preflight["ok"] is False
    assert missing_preflight["failures"][0]["check"] == "script"

    run_checkpoint.save(
        tmp_path,
        "4",
        {
            "stage": "implement",
            "stages": {
                "preflight": {**PREFLIGHT, "critic": False},
                "spec": SPECIFIED,
                "settledSpec": SPECIFIED,
                "ticketCheck": CHECKED,
                "implement": IMPLEMENTED,
            },
            "state": {"filesChanged": ["src/links.py"]},
        },
    )
    resumed_labels: list[str] = []

    async def resume_agent(
        prompt: str, *, schema: object = None, role: str | None = None
    ) -> object:
        del prompt, schema
        resumed_labels.append(role or "")
        return REVIEW

    resumed_result = asyncio.run(
        ns["run_pipeline"](
            {"ref": "4", "root": str(tmp_path), "resume": True},
            agent=resume_agent,
            phase=lambda _: None,
            log=lambda *_: None,
            pipeline_js=PIPELINE_JS,
            inject_stance=False,
        )
    )
    assert resumed_result["verdict"] == "approve"
    assert resumed_labels == ["review"]


def test_pipeline_py_handles_parallel_agents_and_error_propagation(tmp_path: Path) -> None:
    ns = load_pipeline_module()
    parallel_js = tmp_path / "parallel.js"
    parallel_js.write_text(
        "phase('Fan out')\n"
        "log('starting', 2)\n"
        "const [a, b] = await Promise.all([\n"
        "  agent('first', { label: 'A', schema: { type: 'string' } }),\n"
        "  agent('second', { label: 'B' }),\n"
        "])\n"
        "return { a, b }\n",
        encoding="utf-8",
    )
    seen_phases: list[str] = []
    seen_logs: list[str] = []

    async def concurrent_agent(prompt: str, *, schema: object, role: str | None) -> str:
        await asyncio.sleep(0.01 if role == "A" else 0.0)
        assert isinstance(schema, dict)
        return f"{role}:{prompt}"

    out = asyncio.run(
        ns["run_pipeline"](
            {},
            agent=concurrent_agent,
            phase=seen_phases.append,
            log=seen_logs.append,
            pipeline_js=parallel_js,
        )
    )
    assert out == {"a": "A:first", "b": "B:second"}
    assert seen_phases == ["Fan out"]
    assert seen_logs == ["starting 2"]

    async def failing_agent(prompt: str, *, schema: object, role: str | None) -> str:
        msg = f"boom {role} {prompt} {bool(schema)}"
        raise ValueError(msg)

    with pytest.raises(RuntimeError, match="boom A first True"):
        asyncio.run(
            ns["run_pipeline"](
                {},
                agent=failing_agent,
                phase=seen_phases.append,
                log=seen_logs.append,
                pipeline_js=parallel_js,
            )
        )


def test_pipeline_py_blocks_cleanly_when_runtime_or_js_is_missing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ns = load_pipeline_module()

    async def unused(*_args: object, **_kwargs: object) -> object:
        raise AssertionError

    missing_js = asyncio.run(
        ns["run_pipeline"](
            {},
            agent=unused,
            phase=lambda _: None,
            log=lambda *_: None,
            pipeline_js=tmp_path / "missing.js",
        )
    )
    assert missing_js["verdict"] == "blocked"
    assert missing_js["preflight"]["failures"][0]["check"] == "workflow"

    missing_node = asyncio.run(
        ns["run_pipeline"](
            {},
            agent=unused,
            phase=lambda _: None,
            log=lambda *_: None,
            pipeline_js=PIPELINE_JS,
            node_bin="",
        )
    )
    assert missing_node["verdict"] == "blocked"
    assert missing_node["preflight"]["failures"][0]["check"] == "runtime"

    monkeypatch.setenv("CLAUDE_PLUGIN_ROOT", str(PIPELINE_JS.parents[1]))
    assert ns["resolve_pipeline_js"]({}) == PIPELINE_JS.resolve()
    monkeypatch.delenv("CLAUDE_PLUGIN_ROOT", raising=False)
    monkeypatch.delenv("RATCHET_PLUGIN", raising=False)
    assert (
        ns["resolve_pipeline_js"](
            {"preflight": str(PIPELINE_JS.parents[1] / "scripts/feature_preflight.py")}
        )
        == PIPELINE_JS.resolve()
    )
