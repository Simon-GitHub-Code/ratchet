from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
from typing import Any

import pytest

import holdout
from ratchet_guards import hook, manifest
from tests.repos import commit, git, repository, write
from tests.test_pipeline import CHECKED, IMPLEMENTED, PREFLIGHT, REVIEW, SPECIFIED, _run
from tests.test_pipeline_py import PIPELINE_JS, load_pipeline_module


def _init_repo(tmp_path: Path, name: str = "repo") -> Path:
    return repository(
        tmp_path / name,
        {
            "src/app.py": (
                "def public_api(x: int) -> int:\n    return _helper(x)\n\n"
                "def _helper(x: int) -> int:\n    return x + 1\n"
            ),
            "src/types.pyi": "def public_api(x: int) -> int: ...\n",
            "tests/acceptance/test_spec.py": (
                "def test_behavior():\n    raise AssertionError('missing behavior')\n"
            ),
            "GLOSSARY.md": "# Glossary\n\n**Widget**: a product item.\n",
            "docs/adr/0001-core.md": "# ADR 0001\n\nCore rule.\n",
            "docs/tickets/01-widget.md": "# Ticket 01\n\nBuild widget API.\n",
        },
    )


def test_holdout_lock_verify_status_and_tamper(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = _init_repo(tmp_path)
    (repo / "docs/features/widget").mkdir(parents=True)
    (repo / "docs/features/widget/verdict.json").write_text(
        json.dumps({"slug": "widget", "verdict": "approve"}), encoding="utf-8"
    )
    assert holdout.main(["holdout.py", "status", "--root", str(repo)]) == 0
    assert "inactive (no lockfile)" in capsys.readouterr().out

    red_script = (
        "import sys; print('stdout note'); print('missing behavior', file=sys.stderr); sys.exit(1)"
    )
    assert (
        holdout.main(
            [
                "holdout.py",
                "lock",
                "--slug",
                "widget",
                "--paths",
                "tests/acceptance/test_spec.py",
                "tests/acceptance/test_spec.py",
                "--prove-red-cmd",
                sys.executable,
                "-c",
                red_script,
                "--expect",
                "missing behavior",
                "--root",
                str(repo),
            ]
        )
        == 0
    )
    assert "locked 1 file(s) for widget (proved_red=True)" in capsys.readouterr().out

    lock_doc = json.loads((repo / holdout.LOCK_REL).read_text(encoding="utf-8"))
    assert (lock_doc["version"], lock_doc["slug"], lock_doc["active"], lock_doc["proved_red"]) == (
        1,
        "widget",
        True,
        True,
    )
    assert "missing behavior" in lock_doc["red_output_excerpt"]
    assert lock_doc["paths"] == ["tests/acceptance/test_spec.py"]
    assert len(lock_doc["digests"]["tests/acceptance/test_spec.py"]) == 64

    verdict_doc = json.loads(
        (repo / "docs/features/widget/verdict.json").read_text(encoding="utf-8")
    )
    assert verdict_doc["verdict"] == "approve"
    assert verdict_doc["holdouts"]["digests"] == lock_doc["digests"]

    assert (
        holdout.main(["holdout.py", "verify", "--slug", "widget", "--root", str(repo), "--json"])
        == 0
    )
    assert json.loads(capsys.readouterr().out)["ok"] is True
    assert holdout.main(["holdout.py", "status", "--root", str(repo)]) == 0
    assert "active slug=widget verified=1 mismatches=0" in capsys.readouterr().out

    write(repo, "tests/acceptance/test_spec.py", "def test_behavior():\n    assert True\n")
    assert holdout.main(["holdout.py", "verify", "--slug", "widget", "--root", str(repo)]) == 1
    captured = capsys.readouterr()
    assert "mismatches=1" in captured.out
    assert "modified: tests/acceptance/test_spec.py" in captured.err
    assert holdout.main(["holdout.py", "status", "--root", str(repo)]) == 1
    capsys.readouterr()

    (repo / "tests/acceptance/test_spec.py").unlink()
    assert holdout.main(["holdout.py", "verify", "--root", str(repo)]) == 1
    assert "missing: tests/acceptance/test_spec.py" in capsys.readouterr().err


def test_holdout_unlock_with_dispute(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    repo = _init_repo(tmp_path)
    assert (
        holdout.main(
            [
                "holdout.py",
                "lock",
                "--slug",
                "widget",
                "--paths",
                "tests/acceptance/test_spec.py",
                "--verdict",
                "docs/features/widget/new-verdict.json",
                "--root",
                str(repo),
            ]
        )
        == 0
    )
    assert "proved_red=False" in capsys.readouterr().out
    write(repo, "docs/disputes/0001-spec-wrong.md", "# Dispute\n")
    assert (
        holdout.main(
            [
                "holdout.py",
                "unlock",
                "--slug",
                "widget",
                "--dispute",
                "docs/disputes/0001-spec-wrong.md",
                "--root",
                str(repo),
            ]
        )
        == 0
    )
    assert "unlocked widget" in capsys.readouterr().out
    unlocked = json.loads((repo / holdout.LOCK_REL).read_text(encoding="utf-8"))
    assert unlocked["active"] is False
    assert unlocked["dispute"] == "docs/disputes/0001-spec-wrong.md"
    assert holdout.main(["holdout.py", "status", "--root", str(repo)]) == 0
    assert "inactive slug=widget" in capsys.readouterr().out
    assert holdout.main(["holdout.py", "verify", "--root", str(repo)]) == 1
    assert "no active holdout lock" in capsys.readouterr().err


def test_holdout_lock_refusals_and_edge_cases(tmp_path: Path) -> None:
    repo = _init_repo(tmp_path)

    assert (
        holdout.lock_holdouts(
            repo, holdout.LockOptions(slug="  ", paths=["tests/acceptance/test_spec.py"])
        )[0]
        == 1
    )
    assert holdout.lock_holdouts(repo, holdout.LockOptions(slug="x", paths=[]))[0] == 1
    assert holdout.lock_holdouts(repo, holdout.LockOptions(slug="x", paths=["   "]))[0] == 1
    assert holdout.lock_holdouts(repo, holdout.LockOptions(slug="x", paths=["."]))[0] == 1
    assert (
        holdout.lock_holdouts(repo, holdout.LockOptions(slug="x", paths=["../outside.py"]))[0] == 1
    )
    assert (
        holdout.lock_holdouts(repo, holdout.LockOptions(slug="x", paths=["tests/nope.py"]))[0] == 1
    )

    code, payload = holdout.lock_holdouts(
        repo,
        holdout.LockOptions(
            slug="x",
            paths=["tests/acceptance/test_spec.py"],
            prove_red_cmd=[f"{sys.executable} -c 'import sys; sys.exit(0)'"],
        ),
    )
    assert code == 1
    assert "passed green" in str(payload["error"])

    code, payload = holdout.lock_holdouts(
        repo,
        holdout.LockOptions(
            slug="x",
            paths=["tests/acceptance/test_spec.py"],
            prove_red_cmd=["   "],
        ),
    )
    assert code == 1
    assert "empty" in str(payload["error"])

    code, payload = holdout.lock_holdouts(
        repo,
        holdout.LockOptions(
            slug="x",
            paths=["tests/acceptance/test_spec.py"],
            prove_red_cmd=["/nonexistent-binary-xyz"],
        ),
    )
    assert code == 1
    assert "could not run" in str(payload["error"])

    code, payload = holdout.lock_holdouts(
        repo,
        holdout.LockOptions(
            slug="x",
            paths=["tests/acceptance/test_spec.py"],
            prove_red_cmd=[sys.executable, "-c", "import sys; print('other'); sys.exit(1)"],
            expect="expected-pattern",
        ),
    )
    assert code == 1
    assert "did not match" in str(payload["error"])


def test_holdout_verdict_malformed_and_atomic_errors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = _init_repo(tmp_path)
    write(repo, "custom/verdict.json", "not-json")
    code, payload = holdout.lock_holdouts(
        repo,
        holdout.LockOptions(
            slug="plain",
            paths=[str(repo / "tests/acceptance/test_spec.py")],
            verdict_path="custom/verdict.json",
        ),
    )
    assert code == 0
    assert payload["verdict_path"] == "custom/verdict.json"

    code, payload = holdout.lock_holdouts(
        repo,
        holdout.LockOptions(
            slug="plain",
            paths=["tests/acceptance/test_spec.py"],
            verdict_path="../escape.json",
        ),
    )
    assert code == 0
    assert payload["verdict_path"] is None

    assert holdout.verify_holdouts(repo, slug="wrong")[0] == 1
    assert holdout.unlock_holdouts(repo, slug="wrong")[0] == 1
    assert holdout.unlock_holdouts(repo, slug="plain", dispute="docs/disputes/missing.md")[0] == 1
    assert holdout.unlock_holdouts(repo, slug="plain")[0] == 0

    (repo / holdout.LOCK_REL).unlink()
    assert holdout.unlock_holdouts(repo, slug="plain")[0] == 1
    write(repo, holdout.LOCK_REL, "{bad json")
    assert holdout.status_holdouts(repo)[0] == 1
    write(repo, holdout.LOCK_REL, "[]")
    assert holdout.status_holdouts(repo)[0] == 1

    def boom_replace(_self: Path, _target: Path) -> Path:
        raise PermissionError

    monkeypatch.setattr(Path, "replace", boom_replace)
    with pytest.raises(PermissionError):
        holdout._write_json_atomic(repo / ".ratchet/fail.json", {"ok": True})  # noqa: SLF001 # -- exercises atomic cleanup


def test_holdout_context_bundle_isolation(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = _init_repo(tmp_path)
    write(repo, ".scratch/draft.py", "def draft(): pass\n")
    (repo / "docs/adr/subdir").mkdir()

    assert (
        holdout.main(
            [
                "holdout.py",
                "context",
                "--ticket",
                "docs/tickets/01-widget.md",
                "--interfaces",
                "src/app.py",
                "src/types.pyi",
                "--root",
                str(repo),
            ]
        )
        == 0
    )
    rendered = capsys.readouterr().out
    assert "# Blind Spec-Test Author Context" in rendered
    assert "Build widget API." in rendered
    assert "**Widget**" in rendered
    assert "Core rule." in rendered
    assert "def public_api(x: int) -> int:" in rendered
    assert "_helper" not in rendered

    assert (
        holdout.main(
            [
                "holdout.py",
                "context",
                "--ticket",
                "docs/tickets/01-widget.md",
                "--glossary",
                "GLOSSARY.md",
                "--adr-dir",
                "docs/adr",
                "--root",
                str(repo),
                "--json",
            ]
        )
        == 0
    )
    bundle = json.loads(capsys.readouterr().out)
    assert bundle["blind"] is True
    assert len(bundle["adrs"]) == 1

    bare = repository(tmp_path / "bare", {"ticket.md": "# Only ticket\n"})
    assert (
        holdout.main(["holdout.py", "context", "--ticket", "ticket.md", "--root", str(bare)]) == 0
    )
    bare_out = capsys.readouterr().out
    assert "# Only ticket" in bare_out
    assert "## Glossary" not in bare_out
    assert "## ADRs" not in bare_out
    assert "## Public Interfaces" not in bare_out

    assert holdout.build_context(repo, ticket="missing.md")[0] == 1
    assert (
        holdout.build_context(repo, ticket="docs/tickets/01-widget.md", glossary="missing.md")[0]
        == 1
    )
    assert (
        holdout.build_context(repo, ticket="docs/tickets/01-widget.md", adr_dir="missing")[0] == 1
    )
    assert (
        holdout.build_context(repo, ticket="docs/tickets/01-widget.md", interfaces=["missing.py"])[
            0
        ]
        == 1
    )
    assert (
        holdout.build_context(
            repo, ticket="docs/tickets/01-widget.md", interfaces=[".scratch/draft.py"]
        )[0]
        == 1
    )
    assert holdout._render_context_markdown({"ticket": "bad"}) == ""  # noqa: SLF001 # -- direct defensive branch check
    assert holdout._print_result("lock", 0, {"lock": "bad"}, as_json=False) == 0  # noqa: SLF001 # -- direct defensive branch check


def test_python_guard_enforces_holdout_write_lock_and_dispute_message(tmp_path: Path) -> None:
    repo = _init_repo(tmp_path, "guarded")
    git(repo, "switch", "-q", "-c", "feat/holdout-guard")
    assert manifest.parse_holdout_lock(None) is None
    assert manifest.parse_holdout_lock("{bad") is None
    assert manifest.parse_holdout_lock('{"active": false}') is None
    parsed = manifest.parse_holdout_lock(
        json.dumps(
            {
                "active": True,
                "paths": [
                    "./tests/acceptance/test_spec.py",
                    "tests/acceptance/test_spec.py",
                    "",
                    "/abs.py",
                    "../escape.py",
                    123,
                ],
            }
        )
    )
    assert parsed is not None
    assert parsed.group_of(".ratchet/holdout-lock.json") is not None
    assert parsed.group_of("tests/acceptance/test_spec.py") is not None
    assert manifest.parse_holdout_lock(json.dumps({"active": True})) is not None

    write(
        repo,
        holdout.LOCK_REL,
        json.dumps(
            {
                "version": 1,
                "slug": "widget",
                "active": True,
                "paths": ["tests/acceptance/test_spec.py"],
            }
        ),
    )

    guard = hook.local_guard(repo)
    edit_verdict = hook.decide(
        {
            "tool_name": "Edit",
            "tool_input": {
                "file_path": "tests/acceptance/test_spec.py",
                "old_string": "missing behavior",
                "new_string": "ok",
            },
            "cwd": str(repo),
        },
        guard,
    )
    assert edit_verdict is not None
    assert edit_verdict.rule == "holdout-lock"
    assert "[ratchet:holdout-lock]" in hook.reason(edit_verdict)
    assert "/ratchet:dispute" in hook.reason(edit_verdict)

    patch_text = "*** Begin Patch\n*** Delete File: .ratchet/holdout-lock.json\n*** End Patch"
    patch_verdict = hook.decide(
        {
            "tool_name": "apply_patch",
            "tool_input": {"patch": patch_text},
            "cwd": str(repo),
        },
        guard,
    )
    assert patch_verdict is not None
    assert patch_verdict.rule == "holdout-lock"

    shell_verdict = hook.decide(
        {
            "tool_name": "Bash",
            "tool_input": {"command": "echo x > tests/acceptance/test_spec.py"},
            "cwd": str(repo),
        },
        guard,
    )
    assert shell_verdict is not None
    assert shell_verdict.rule == "holdout-lock"

    unlocked = hook.decide(
        {
            "tool_name": "Edit",
            "tool_input": {
                "file_path": "src/app.py",
                "old_string": "x + 1",
                "new_string": "x + 2",
            },
            "cwd": str(repo),
        },
        guard,
    )
    assert unlocked is None


def test_pipeline_js_and_py_run_blind_holdout_stage_and_verify_integrity(tmp_path: Path) -> None:
    holdout_answer = {
        "holdoutFiles": ["tests/acceptance/test_expiry.py"],
        "digests": {"tests/acceptance/test_expiry.py": "a" * 64},
        "provedRed": True,
        "redOutput": "AssertionError: missing expiry",
        "locked": True,
        "lockPath": ".ratchet/holdout-lock.json",
    }
    verify_ok = {
        "ok": True,
        "slug": "expiry",
        "verified": [{"path": "tests/acceptance/test_expiry.py", "status": "ok"}],
        "mismatches": [],
        "output": "ok",
    }
    answers: dict[str, Any] = {
        "preflight": {**PREFLIGHT, "critic": False, "criticReason": "young"},
        "spec": SPECIFIED,
        "ticket-check": CHECKED,
        "holdout": holdout_answer,
        "implement": IMPLEMENTED,
        "holdout-verify": verify_ok,
        "review": REVIEW,
    }
    ran = _run(
        {
            "ref": "4",
            "branch": "feature/4-expiry",
            "base": "main",
            "holdout": {"interfaces": ["src/types.pyi"]},
        },
        **answers,
    )
    assert ran["labels"] == [
        "preflight",
        "spec",
        "ticket-check",
        "holdout",
        "implement",
        "holdout-verify",
        "review",
    ]
    assert "STRICT BLINDNESS RULE" in ran["prompts"]["holdout"]
    assert "src/types.pyi" in ran["prompts"]["holdout"]
    assert "GLOSSARY.md" in ran["prompts"]["holdout"]
    assert "docs/adr/" in ran["prompts"]["holdout"]
    assert "[ratchet:holdout-lock]" in ran["prompts"]["implement"]
    assert ran["result"]["verdict"] == "approve"
    assert ran["result"]["holdout"]["verified"] is True
    assert "tests/acceptance/test_expiry.py" in ran["result"]["filesChanged"]

    blocked = _run(
        {"ref": "4", "branch": "feature/4-expiry", "base": "main", "holdout": True},
        **{**answers, "holdout": {**holdout_answer, "provedRed": False}},
    )
    assert blocked["result"]["verdict"] == "blocked"
    assert blocked["labels"] == ["preflight", "spec", "ticket-check", "holdout"]

    tampered = _run(
        {"ref": "4", "branch": "feature/4-expiry", "base": "main", "holdout": True},
        **{
            **answers,
            "holdout-verify": {
                "ok": False,
                "slug": "expiry",
                "verified": [],
                "mismatches": [{"path": "tests/acceptance/test_expiry.py", "status": "modified"}],
                "output": "modified",
            },
        },
    )
    assert tampered["result"]["verdict"] == "request_changes"
    assert any("holdout SHA-256" in r for r in tampered["result"]["verdictForcedBy"])

    repo = _init_repo(tmp_path, "py-pipeline")
    assert (
        holdout.lock_holdouts(
            repo,
            holdout.LockOptions(slug="expiry", paths=["tests/acceptance/test_spec.py"]),
        )[0]
        == 0
    )
    commit(repo, "chore: init")
    ns = load_pipeline_module()
    seen_roles: list[str] = []

    async def fake_agent(prompt: str, *, schema: object = None, role: str | None = None) -> object:
        assert prompt
        assert schema is not None
        label = role or ""
        seen_roles.append(label)
        return answers.get(label)

    py_result = asyncio.run(
        ns["run_pipeline"](
            {
                "ref": "4",
                "branch": "feature/4-expiry",
                "base": "main",
                "root": str(repo),
                "holdout": True,
            },
            agent=fake_agent,
            phase=lambda _p: None,
            log=lambda *_parts: None,
            pipeline_js=PIPELINE_JS,
            direct_preflight=False,
            direct_holdout_verify=True,
        )
    )
    assert "holdout-verify" not in seen_roles
    assert py_result["verdict"] == "approve"
    assert py_result["holdout"]["verified"] is True
