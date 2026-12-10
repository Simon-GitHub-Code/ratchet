import json
from pathlib import Path

import pytest

import audit
import conformance
import doctor
import formal_model
import gatelib
import hooks_installed
import owed
import settings_rules
import triggers

PLUGIN = Path(__file__).resolve().parents[2]
SKILLS = PLUGIN / "skills"


def test_audit_skill_is_read_only_runs_audit_script_and_ends_with_route() -> None:
    text = (SKILLS / "audit/SKILL.md").read_text(encoding="utf-8")
    assert "disable-model-invocation: true" in text
    assert 'scripts/audit.py" --root .' in text
    assert 'scripts/route.py" --root .' in text
    assert "read-only" in text.lower()
    assert "binding-review" in text


def test_default_branch_falls_back_to_main_outside_git(tmp_path: Path) -> None:
    assert audit.default_branch(tmp_path) == "main"


def test_conformance_section_covers_red_warn_and_green() -> None:
    with_then = conformance.Finding("a.md", "broken", conformance.Agent(then=("fix a",)))
    without_then = conformance.Finding("b.md", "also broken", conformance.Agent())
    red = audit.conformance_section([with_then, without_then], ["ignored"])
    assert red.status == "red"
    assert red.summary == "2 failure(s)"
    assert "(fix a)" in red.items[0]
    assert "(" not in red.items[1]
    warn = audit.conformance_section([], ["lint"])
    assert warn.status == "warn"
    assert "lint" in warn.items[0]
    green = audit.conformance_section([], [])
    assert green.status == "green"
    assert green.items == ()


def test_plugin_pin_hooks_settings_and_incidents_sections(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(audit.plugin_pin, "judged", lambda _pin, _plugin: ("mismatch", True))
    bad_pin = audit.plugin_pin_section("", PLUGIN)
    assert (bad_pin.status, bad_pin.items) == ("red", ("mismatch",))
    monkeypatch.setattr(
        audit.plugin_pin, "judged", lambda _pin, _plugin: ("plugin-pin: 0.15.8", False)
    )
    ok_pin = audit.plugin_pin_section("", PLUGIN)
    assert (ok_pin.status, ok_pin.summary) == ("green", "0.15.8")

    monkeypatch.setattr(
        audit.hooks_installed,
        "check",
        lambda _root: hooks_installed.Problem("missing hooks", "run pre-commit install"),
    )
    bad_hooks = audit.hooks_section(tmp_path)
    assert bad_hooks.status == "red"
    assert "run pre-commit install" in bad_hooks.items[0]
    monkeypatch.setattr(audit.hooks_installed, "check", lambda _root: None)
    assert audit.hooks_section(tmp_path).status == "green"
    skipped = audit.hooks_section(tmp_path, probe_hooks=False)
    assert skipped.status == "warn"
    assert "skipped" in skipped.summary
    seen_timeouts: list[float] = []

    def check_with_timeout(_root: Path, *, timeout: float) -> hooks_installed.Problem | None:
        seen_timeouts.append(timeout)
        return None

    monkeypatch.setattr(audit.hooks_installed, "check", check_with_timeout)
    assert audit.hooks_section(tmp_path, hook_timeout=7.5).status == "green"
    assert seen_timeouts == [7.5]
    assert audit.main(["audit.py", "--root", str(tmp_path), "--no-hook-probe"]) == 1

    drift = settings_rules.Drift("missing rule", settings_rules.Fault.MISSING)
    monkeypatch.setattr(audit.settings_rules, "drifts", lambda _root: [drift])
    bad_settings = audit.settings_section(tmp_path)
    assert (bad_settings.status, bad_settings.items) == ("red", ("missing rule",))
    monkeypatch.setattr(audit.settings_rules, "drifts", lambda _root: [])
    assert audit.settings_section(tmp_path).status == "green"

    inc = conformance.Finding("docs/incidents/0001.md", "missing bite", conformance.Agent())
    monkeypatch.setattr(audit.conformance, "check_incidents", lambda _root: [inc])
    bad_inc = audit.incidents_section(tmp_path)
    assert bad_inc.status == "red"
    assert "docs/incidents/0001.md" in bad_inc.items[0]
    monkeypatch.setattr(audit.conformance, "check_incidents", lambda _root: [])
    assert audit.incidents_section(tmp_path).status == "green"


def test_triggers_and_formal_sections(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    sg = triggers.Owed("formal verification", "code:formal-model", "formal", 2)
    rv = triggers.Owed("stored data", "code:stored-format", "stored", 1)
    monkeypatch.setattr(audit.triggers, "owed", lambda _root: [sg])
    monkeypatch.setattr(audit.triggers, "reviews_owed", lambda _root: [rv])
    trig_warn = audit.triggers_section(tmp_path)
    assert trig_warn.status == "warn"
    assert len(trig_warn.items) == 2
    monkeypatch.setattr(audit.triggers, "owed", lambda _root: [])
    monkeypatch.setattr(audit.triggers, "reviews_owed", lambda _root: [])
    assert audit.triggers_section(tmp_path).status == "green"

    monkeypatch.setattr(audit.formal_model, "read", lambda _b: None)
    assert audit.formal_section(tmp_path, "", "main").summary == "no formal model declared"
    model = formal_model.Formal(("formal/*.tla",), ("src/*.py",), "aaaa111122223333")
    monkeypatch.setattr(audit.formal_model, "read", lambda _b: model)
    monkeypatch.setattr(
        audit.formal_model,
        "behind",
        lambda _r, _b, _f: formal_model.Behind("aaaa111122223333", "bbbb444455556666"),
    )
    behind_with_head = audit.formal_section(tmp_path, "", "main")
    assert behind_with_head.status == "warn"
    assert "bbbb44445555" in behind_with_head.summary
    monkeypatch.setattr(
        audit.formal_model,
        "behind",
        lambda _r, _b, _f: formal_model.Behind("aaaa111122223333", ""),
    )
    behind_no_head = audit.formal_section(tmp_path, "", "main")
    assert "head" not in behind_no_head.summary
    monkeypatch.setattr(audit.formal_model, "behind", lambda _r, _b, _f: None)
    assert audit.formal_section(tmp_path, "", "main").status == "green"


def test_formal_section_checks_manifest_cache_and_planted_fault_specs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    model = formal_model.Formal(("formal/*.tla",), ("src/*.py",), "aaaa111122223333")
    bad_root = tmp_path / "formal-bad-manifest"
    (bad_root / "formal").mkdir(parents=True)
    (bad_root / "formal/manifest.toml").write_text("not = [", encoding="utf-8")
    monkeypatch.setattr(audit.formal_model, "read", lambda _b: None)
    bad_sec = audit.formal_section(bad_root, "", "main")
    assert bad_sec.status == "red"
    assert "invalid formal/manifest.toml" in bad_sec.items[0]

    miss_root = tmp_path / "formal-missing-spec"
    (miss_root / "formal").mkdir(parents=True)
    (miss_root / "formal/manifest.toml").write_text(
        "version = 1\n"
        '[[model]]\nname = "a"\nbackend = "state-machine-spec"\nspec = "formal/missing.toml"\n'
        '[[model]]\nname = "b"\nbackend = "state-machine-spec"\nspec = "formal/b.toml"\n'
        'planted_fault_spec = "formal/missing_fault.toml"\n',
        encoding="utf-8",
    )
    (miss_root / "formal/b.toml").write_text(
        '[init]\nx = 0\n[[invariant]]\nname = "i"\nexpr = "x == 0"\n', encoding="utf-8"
    )
    miss_sec = audit.formal_section(miss_root, "", "main")
    assert miss_sec.status == "red"
    assert len(miss_sec.items) == 2

    ok_root = tmp_path / "formal-ok"
    audit.formal_engine.init_formal(ok_root, backend="state-machine-spec", name="counter")
    uncached = audit.formal_section(ok_root, "", "main")
    assert uncached.status == "warn"
    assert "no cached run" in uncached.items[0]

    audit.formal_engine.run_check(ok_root)
    passed_sec = audit.formal_section(ok_root, "", "main")
    assert passed_sec.status == "green"
    assert "1/1 model(s) passing" in passed_sec.summary

    monkeypatch.setattr(audit.formal_model, "read", lambda _b: model)
    monkeypatch.setattr(
        audit.formal_model,
        "behind",
        lambda _r, _b, _f: formal_model.Behind("aaaa111122223333", "bbbb444455556666"),
    )
    behind_with_manifest = audit.formal_section(ok_root, "", "main")
    assert behind_with_manifest.status == "warn"
    assert "1/1 passing" in behind_with_manifest.summary

    (ok_root / ".ratchet/formal-cache.json").write_text(
        json.dumps(
            {
                "version": 1,
                "entries": {
                    "k1": {"name": "counter", "passed": False, "detail": "invariant broken"}
                },
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(audit.formal_model, "read", lambda _b: None)
    failed_cache = audit.formal_section(ok_root, "", "main")
    assert failed_cache.status == "red"
    assert "invariant broken" in failed_cache.items[0]


def test_formal_section_surfaces_deep_formal_metrics(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(audit.formal_model, "read", lambda _b: None)
    deep_only = tmp_path / "formal-deep-only"
    audit.formal_deep.record_deep_check(
        deep_only, engine="policy", target="authz", passed=True, detail="ok"
    )
    deep_green = audit.formal_section(deep_only, "", "main")
    assert deep_green.status == "green"
    assert "1/1 deep formal check(s) passing" in deep_green.summary

    audit.formal_deep.record_deep_check(
        deep_only, engine="conservation", target="ledger", passed=False, detail="drift 1/3"
    )
    deep_red = audit.formal_section(deep_only, "", "main")
    assert deep_red.status == "red"
    assert any("conservation:ledger" in item for item in deep_red.items)


def test_owed_and_opt_ins_sections(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:

    monkeypatch.setattr(audit.owed, "read", lambda _r: owed.Ledger((), ("bad toml",)))
    assert audit.owed_section(tmp_path).status == "red"
    entry = owed.Entry("a.md", "rule", "problem", "0.15.0")
    monkeypatch.setattr(audit.owed, "read", lambda _r: owed.Ledger((entry,), ()))
    monkeypatch.setattr(audit.owed, "comments", lambda _r: [entry])
    with_comments = audit.owed_section(tmp_path)
    assert with_comments.status == "warn"
    assert "1 owed comment(s)" in with_comments.summary
    monkeypatch.setattr(audit.owed, "comments", lambda _r: [])
    no_comments = audit.owed_section(tmp_path)
    assert "owed comment" not in no_comments.summary
    monkeypatch.setattr(audit.owed, "read", lambda _r: owed.Ledger((), ()))
    assert audit.owed_section(tmp_path).status == "green"

    offered = [conformance.Finding("justfile", "custom jobs", conformance.Agent())]
    monkeypatch.setattr(audit.upgrade, "available_opt_ins", lambda _r: (("Build", "desc"),))
    opt_warn = audit.opt_ins_section(tmp_path, offered)
    assert opt_warn.status == "warn"
    assert len(opt_warn.items) == 2
    monkeypatch.setattr(audit.upgrade, "available_opt_ins", lambda _r: ())
    assert audit.opt_ins_section(tmp_path, []).status == "green"


def test_thresholds_budgets_records_and_binding_review_sections(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    thresholds = tmp_path / gatelib.THRESHOLDS
    thresholds.parent.mkdir(parents=True)
    thresholds.write_text("[broken\n", encoding="utf-8")
    assert audit.parse_thresholds(tmp_path) == (False, set())
    thresholds.write_text("ceilings = 3\n", encoding="utf-8")
    assert audit.parse_thresholds(tmp_path) == (False, set())
    thresholds.write_text("[ceilings]\nloop = { seconds = true }\nseconds = 4\n", encoding="utf-8")
    assert audit.parse_thresholds(tmp_path) == (False, set())
    thresholds.write_text(
        "[ceilings.loop]\nseconds = 180\n[ceilings.seconds]\nlint = 10\nbad = true\n",
        encoding="utf-8",
    )
    assert audit.parse_thresholds(tmp_path) == (True, {"lint"})

    binding = (
        "# Binding\n\n"
        "## Gates\n\n"
        "| Question | Tool | Tier | Threshold source | Entry point |\n"
        "| --- | --- | --- | --- | --- |\n"
        "| lint | ruff | 0 | `quality/thresholds.toml` | `just lint` |\n"
        "| types | mypy | 0 | `quality/thresholds.toml` | `just types` |\n"
        "| doc | none: not a library | 1 | `none` | `just doc` |\n"
        "| sym | none: no tool; ADR 0002 | 2 | `none` | `just sym` |\n"
        "| fuzz | later: code:untrusted-input | 2 | `none` | `just fuzz` |\n"
        "| empty |  | 1 | `none` |  |\n"
    )
    monkeypatch.setattr(audit.route, "loop_proposals", lambda _r: [])
    monkeypatch.setattr(audit.route, "ceiling_proposals", lambda _r: [])
    monkeypatch.setattr(audit.route, "slow_bite_proposals", lambda _r: [])
    green_budgets = audit.budgets_section(tmp_path, binding)
    assert green_budgets.status == "green"
    assert "1/2 bound gate(s) unbounded" in green_budgets.summary
    thresholds.write_text("", encoding="utf-8")
    warn_budgets = audit.budgets_section(tmp_path, binding)
    assert warn_budgets.status == "warn"

    review = audit.binding_review_section(binding)
    assert review.summary == "2 bound, 1 standing none, 1 later"
    assert len(review.items) == 2

    assert audit.open_disputes(tmp_path) == []
    disputes = tmp_path / "docs/disputes"
    disputes.mkdir(parents=True)
    (disputes / "0001-open.md").write_text("# 0001\n\n- Status: open\n", encoding="utf-8")
    (disputes / "0002-closed.md").write_text("# 0002\n\n- Status: upheld\n", encoding="utf-8")
    (disputes / "0003-link.md").symlink_to(disputes / "0001-open.md")
    assert audit.open_disputes(tmp_path) == ["open dispute: docs/disputes/0001-open.md"]

    monkeypatch.setattr(audit.route, "expired_switches", lambda _r: ["flag"])
    monkeypatch.setattr(audit.documents, "stale", lambda _r: [("docs/a.md", "src/b.py")])
    rec_warn = audit.records_section(tmp_path)
    assert rec_warn.status == "warn"
    assert len(rec_warn.items) == 3
    (disputes / "0001-open.md").unlink()
    monkeypatch.setattr(audit.route, "expired_switches", lambda _r: [])
    monkeypatch.setattr(audit.documents, "stale", lambda _r: [])
    assert audit.records_section(tmp_path).status == "green"


def test_life_events_section_covers_fresh_declined_undeclared_and_all_declared(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    events = list(audit.application_types.load().events)
    first, second = events[0], events[1]
    monkeypatch.setattr(
        audit.application_types,
        "signs_seen",
        lambda _r: {first: {"a/**": "a/x.py"}, second: {"b/**": "b/y.py"}},
    )
    monkeypatch.setattr(audit.route, "declined_signs", lambda _r: {(second, "b/**")})
    warn = audit.life_events_section(tmp_path, "- Life events: none\n")
    assert warn.status == "warn"
    assert "declared: none" in warn.summary
    assert any(item.startswith(f"undeclared `{first}`") for item in warn.items)
    assert any(item.startswith(f"previously declined `{second}`") for item in warn.items)

    monkeypatch.setattr(audit.application_types, "signs_seen", lambda _r: {})
    monkeypatch.setattr(audit.route, "declined_signs", lambda _r: set())
    partial = audit.life_events_section(tmp_path, f"- Life events: {first}\n")
    assert partial.status == "green"
    assert f"declared: {first}" in partial.summary
    assert "undeclared (" in partial.summary

    all_declared = audit.life_events_section(tmp_path, f"- Life events: {', '.join(events)}\n")
    assert all_declared.status == "green"
    assert "all events declared" in all_declared.summary


def test_audit_and_main_render_text_and_json_with_exit_codes(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    empty_code = audit.main(["audit.py", "--root", str(tmp_path), "--plugin", str(PLUGIN)])
    assert empty_code == 1
    out = capsys.readouterr().out
    assert out.startswith("ratchet-audit: red (")
    assert "[red]   conformance:" in out

    json_code = audit.main(["audit.py", "--root", str(tmp_path), "--plugin", str(PLUGIN), "--json"])
    assert json_code == 1
    payload = json.loads(capsys.readouterr().out)
    assert payload["verdict"] == "red"
    assert payload["counts"]["red"] >= 1
    assert any(section["name"] == "conformance" for section in payload["sections"])

    green_sections = [
        audit.Section("conformance", "green", "0 failures"),
        audit.Section("owed", "warn", "1 entry(ies)", ("a: b",)),
    ]
    monkeypatch.setattr(audit, "audit", lambda _r, _p: green_sections)
    assert audit.main(["audit.py", "--root", str(tmp_path)]) == 0
    green_out = capsys.readouterr().out
    assert green_out.startswith("ratchet-audit: green (0 red, 1 warn, 1 green)\n")
    assert "  - a: b\n" in green_out
    assert audit.main(["audit.py", "--root", str(tmp_path), "--json"]) == 0
    green_payload = json.loads(capsys.readouterr().out)
    assert green_payload["verdict"] == "green"
    assert green_payload["counts"] == {"red": 0, "warn": 1, "green": 1}


def test_audit_runtime_health_fast_and_area_modes(tmp_path: Path) -> None:
    assert audit.runtime_health_section(tmp_path).status == "green"
    timing = tmp_path / ".ratchet/timing.jsonl"
    timing.parent.mkdir(parents=True)
    timing.write_text(
        "\n".join(
            [
                json.dumps(
                    {"key": "lint", "seconds": 1.0, "ceiling": 10.0, "exit": 0, "tree": "t1"}
                ),
                json.dumps({"key": "", "seconds": 1.0}),
                json.dumps({"key": "types", "seconds": True, "ceiling": 5.0}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    assert audit.runtime_health_section(tmp_path).status == "green"

    def timing_row(gate: str, **fields: object) -> str:
        return json.dumps({"key": gate, **fields})

    timing.write_text(
        "\n".join(
            [
                timing_row("lint", seconds=12.5, ceiling=5.0, exit=0, tree="t1"),
                timing_row("test", seconds=2.0, exit=0, tree="t2"),
                timing_row("test", seconds=2.1, exit=1, tree="t2"),
                timing_row("mutation-shard-1", seconds=10.0, exit=0, tree="t3"),
                timing_row("mutation-shard-2", seconds=45.0, exit=0, tree="t3"),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    rh = audit.runtime_health_section(tmp_path)
    assert rh.status == "warn"
    assert any("slow gate `lint`" in item for item in rh.items)
    assert any("flaky gate `test`" in item for item in rh.items)
    assert any("mutation shard skew" in item for item in rh.items)

    timing.write_text(
        "\n".join(
            [
                timing_row("mutation-shard-1", seconds=20.0, exit=0),
                timing_row("mutation-shard-2", seconds=22.0, exit=0),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    assert audit.runtime_health_section(tmp_path).status == "green"

    assert audit.hook_latency_section(tmp_path, PLUGIN, probe_hooks=False).status == "warn"
    assert audit.hook_latency_section(tmp_path, PLUGIN, probe_hooks=True).name == "hook-latency"
    assert audit.pin_cache_section(tmp_path, PLUGIN).name == "pin-cache"
    assert audit.worktrees_section(tmp_path).name == "worktrees"
    assert audit.selected_sections(None) is None
    assert "hook-latency" in (audit.selected_sections(["speed"]) or set())

    fast_sections = audit.audit(
        tmp_path,
        PLUGIN,
        options=audit.AuditOptions(fast=True, areas=("speed",)),
    )
    assert {sec.name for sec in fast_sections} == {"budgets", "runtime-health", "hook-latency"}
    assert any(sec.name == "hook-latency" and sec.status == "warn" for sec in fast_sections)


def test_audit_sarif_fix_plan_and_snapshot_diff(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    sarif_sections = [
        audit.Section("conformance", "red", "1 failure(s)", ("docs/process/binding.md: bad",)),
        audit.Section("hooks", "warn", "skipped"),
        audit.Section("owed", "green", "0 owed"),
    ]
    sarif = json.loads(audit.render_sarif(sarif_sections, plugin=PLUGIN))
    assert sarif["version"] == "2.1.0"
    assert sarif["$schema"] == audit.SARIF_SCHEMA
    results = sarif["runs"][0]["results"]
    assert len(results) == 2
    assert results[0]["level"] == "error"
    assert results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"] == (
        "docs/process/binding.md"
    )
    assert results[1]["level"] == "warning"

    plan = audit.build_fix_plan(sarif_sections)
    assert plan["branch"] == "chore/ratchet-audit-fixes"
    assert len(plan["steps"]) == 2

    assert audit.snapshot_keys([]) is None
    assert audit.snapshot_keys({"sections": "bad"}) is None
    assert audit.snapshot_keys({"sections": ["bad"]}) is None
    assert audit.snapshot_keys({"sections": [{"name": 1}]}) is None
    snap_keys = audit.snapshot_keys(
        {
            "sections": [
                {"name": "a", "status": "green", "summary": "ok", "items": []},
                {"name": "b", "status": "warn", "summary": "w", "items": []},
                {"name": "c", "status": "red", "summary": "r", "items": ["x"]},
            ]
        }
    )
    assert snap_keys == {("b", "warn", "w"), ("c", "red", "x")}

    snap_file = tmp_path / "snaps/base.json"
    monkeypatch.setattr(audit, "audit", lambda _r, _p, **_kw: sarif_sections)
    assert (
        audit.main(
            [
                "audit.py",
                "--root",
                str(tmp_path),
                "--fast",
                "--fix-plan",
                "--snapshot",
                str(snap_file),
            ]
        )
        == 1
    )
    assert "fix-plan: branch `chore/ratchet-audit-fixes`" in capsys.readouterr().out
    assert snap_file.is_file()

    newer_sections = [
        audit.Section("hooks", "warn", "skipped"),
        audit.Section("worktrees", "warn", "1 temp", ("temp worktree: /tmp/x",)),
        audit.Section("owed", "green", "0 owed"),
    ]
    monkeypatch.setattr(audit, "audit", lambda _r, _p, **_kw: newer_sections)
    assert (
        audit.main(
            [
                "audit.py",
                "--root",
                str(tmp_path),
                "--fast",
                "--fix-plan",
                "--diff",
                str(snap_file),
            ]
        )
        == 0
    )
    assert "snapshot-diff: +1 new, -1 resolved, 1 unchanged" in capsys.readouterr().out

    assert (
        audit.main(
            [
                "audit.py",
                "--root",
                str(tmp_path),
                "--fast",
                "--format",
                "json",
                "--fix-plan",
                "--diff",
                str(snap_file),
            ]
        )
        == 0
    )
    diff_json = json.loads(capsys.readouterr().out)
    assert diff_json["diff"]["unchanged"] == 1
    assert "fix_plan" in diff_json

    assert audit.main(["audit.py", "--root", str(tmp_path), "--fast", "--format", "sarif"]) == 0
    assert json.loads(capsys.readouterr().out)["version"] == "2.1.0"

    missing_diff = str(tmp_path / "no.json")
    assert audit.main(["audit.py", "--root", str(tmp_path), "--fast", "--diff", missing_diff]) == 2
    assert "cannot read snapshot" in capsys.readouterr().err

    bad_snap = tmp_path / "bad.json"
    bad_snap.write_text('{"sections": "nope"}', encoding="utf-8")
    assert audit.main(["audit.py", "--root", str(tmp_path), "--fast", "--diff", str(bad_snap)]) == 2
    assert "invalid snapshot format" in capsys.readouterr().err


def test_doctor_section_appends_action_when_not_green(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        doctor,
        "check_hook_latency",
        lambda _r, _p: doctor.CheckResult(
            "hook-latency", "warn", "slow", ("guard=80ms",), "run /ratchet:doctor"
        ),
    )
    section = audit.hook_latency_section(tmp_path, PLUGIN)
    assert section.status == "warn"
    assert section.items == ("guard=80ms", "next: run /ratchet:doctor")


def test_adr_tripwires_section_covers_empty_ok_skipped_no_data_tripped_and_errors(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert audit.adr_tripwires_section(tmp_path) == audit.Section(
        "adr-tripwires", "green", "no ADR tripwires declared"
    )
    adr_dir = tmp_path / "docs/adr"
    adr_dir.mkdir(parents=True)
    (adr_dir / "0001-mixed.md").write_text(
        "---\n"
        "status: accepted\n"
        "tripwires:\n"
        "  - kind: telemetry\n"
        "    metric: gate_p95_seconds\n"
        "    gate: test\n"
        '    op: ">"\n'
        "    threshold: 10.0\n"
        "  - kind: telemetry\n"
        "    metric: flake_rate\n"
        '    op: ">"\n'
        "    threshold: 0.1\n"
        "  - kind: command\n"
        '    command: ["python3", "-c", "print(1)"]\n'
        "---\n# Mixed\n",
        encoding="utf-8",
    )
    timing = tmp_path / ".ratchet/timing.jsonl"
    timing.parent.mkdir(parents=True)
    timing.write_text(json.dumps({"key": "test", "seconds": 2.0, "exit": 0}) + "\n")
    green = audit.adr_tripwires_section(tmp_path)
    assert green.status == "green"
    assert green.summary == "1 ok, 1 no-data, 1 skipped (--run-tripwire-commands)"

    green_ran = audit.adr_tripwires_section(tmp_path, run_commands=True)
    assert green_ran.status == "green"
    assert green_ran.summary == "2 ok, 1 no-data"

    (adr_dir / "0002-only-ok.md").write_text(
        "---\nstatus: accepted\ntripwire:\n  kind: telemetry\n  metric: gate_duration_seconds\n"
        '  gate: test\n  op: ">"\n  threshold: 10.0\n---\n# Ok\n',
        encoding="utf-8",
    )
    (adr_dir / "0001-mixed.md").unlink()
    only_ok = audit.adr_tripwires_section(tmp_path)
    assert only_ok == audit.Section("adr-tripwires", "green", "1 ok")

    (adr_dir / "0003-bad.md").write_text(
        "---\n"
        "status: accepted\n"
        "tripwires:\n"
        "  - kind: telemetry\n"
        "    metric: gate_p95_seconds\n"
        "    gate: test\n"
        '    op: ">"\n'
        "    threshold: 1.0\n"
        "  - kind: nope\n"
        "---\n# Bad\n",
        encoding="utf-8",
    )
    red = audit.adr_tripwires_section(tmp_path)
    assert red.status == "red"
    assert red.summary == "1 tripped, 1 error(s), 1 ok"
    assert any(item.startswith("refuted (tripped): docs/adr/0003-bad.md:") for item in red.items)
    assert any(item.startswith("invalid tripwire: docs/adr/0003-bad.md:") for item in red.items)

    code = audit.main(
        [
            "audit.py",
            "--root",
            str(tmp_path),
            "--area",
            "lifecycle",
            "--run-tripwire-commands",
        ]
    )
    assert code == 1
    assert "adr-tripwires" in capsys.readouterr().out


def test_gate_efficiency_section_and_gates_area(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    empty = audit.gate_efficiency_section(tmp_path)
    assert empty.status == "green"
    assert "no gate timing records" in empty.summary

    timing = tmp_path / ".ratchet/timing.jsonl"
    timing.parent.mkdir(parents=True, exist_ok=True)
    timing.write_text(
        json.dumps({"key": "lint", "seconds": 1.5, "exit": 1}) + "\n",
        encoding="utf-8",
    )
    healthy = audit.gate_efficiency_section(tmp_path)
    assert healthy.status == "green"
    assert "0 prune candidates" in healthy.summary

    timing.write_text(
        "\n".join(
            [
                json.dumps({"key": "lint", "seconds": 1.5, "exit": 1}),
                json.dumps({"key": "slow-zero", "seconds": 25.0, "exit": 0}),
                json.dumps({"key": "slow-zero", "seconds": 35.0, "exit": 0}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    flagged = audit.gate_efficiency_section(tmp_path)
    assert flagged.status == "warn"
    assert "1/2 gate(s)" in flagged.summary
    assert any("slow-zero" in item and "p95=35.0s" in item for item in flagged.items)

    assert audit.main(["audit.py", "--root", str(tmp_path), "--area", "gates"]) == 0
    assert "gate-efficiency:" in capsys.readouterr().out
