from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

import formal
import formal_deep
import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Sequence

ROOT = Path(__file__).resolve().parents[2]

LOCK_SPEC = (
    "max_states = 500\n\n"
    '[init]\nlocked = false\ncount = 0\nmode = "idle"\n\n'
    '[[action]]\nname = "acquire"\nguard = "locked == false && count < 2"\n'
    'updates = ["locked = true", "count = count + 1", "mode = \\"held\\""]\n\n'
    '[[action]]\nname = "release"\nguard = "locked == true"\n'
    'updates = ["locked = false", "mode = \\"idle\\""]\n\n'
    '[[invariant]]\nname = "bounded_count"\nexpr = "count <= 2"\n'
)

POLICY_SPEC = (
    'default = "deny"\n\n'
    "[domains]\n"
    'role = ["anon", "member", "admin"]\n'
    "same_tenant = [false, true]\n"
    "level = [0, 1]\n"
    'action = ["read", "delete"]\n\n'
    '[[rule]]\nname = "admin_same_tenant"\neffect = "allow"\n'
    "when = 'role == \"admin\" and same_tenant == true and level >= 0'\n\n"
    '[[rule]]\nname = "member_read"\neffect = "allow"\n'
    'when = \'role == "member" and same_tenant and action == "read"\'\n\n'
    '[[property]]\nname = "tenant_isolation"\nexpr = "not same_tenant => not allow"\n\n'
    '[[property]]\nname = "default_deny_anon"\nexpr = \'role == "anon" => deny\'\n\n'
    '[[property]]\nname = "no_member_delete"\n'
    'expr = \'(role == "member" and action == "delete") => not allow\'\n'
)


def _native_bin() -> Path | None:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured and Path(configured).is_file():
        return Path(configured)
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    return None


def test_trace_check_conformance_and_all_drift_kinds(tmp_path: Path) -> None:
    spec_path = tmp_path / "lock.toml"
    spec_path.write_text(LOCK_SPEC, encoding="utf-8")
    spec = formal_deep.load_state_machine_spec(spec_path)

    tla_path = tmp_path / "lock.tla"
    tla_path.write_text(
        "\\* comment\nVARIABLES x\nInit == /\\ x = 0\n"
        "Inc == /\\ x < 2\n  /\\ x' = x + 1\n"
        "NoGuard == /\\ x' = x\n"
        "Next == Inc \\/ NoGuard \\/\nInvCap == x <= 2\n",
        encoding="utf-8",
    )
    tla_spec = formal_deep.load_state_machine_spec(tla_path)
    assert tla_spec["init"] == {"x": 0}
    assert formal_deep.render_drift_mermaid([]) == "stateDiagram-v2\n"

    for bad_tla in (
        "Init == x = 0\n",
        "Init == bad_clause\nNext == A\nA == x' = 1\nInv == true\n",
        "Init == x = 0\nNext == Missing\nInv == true\n",
        "Init == x = 0\nNext == A\nA == x' = 1\n",
    ):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.parse_text_state_spec(bad_tla)
    assert formal_deep.parse_text_state_spec(
        "Init == /\\ x = 0 /\\\nNext == A\nA == /\\ x' = 1 /\\\nInv == x >= 0\n"
    )["init"] == {"x": 0}
    assert formal_deep._collect_state_defs("orphan line\nInit == x = 0\n") == {"Init": "x = 0"}  # noqa: SLF001 # -- direct parser branch coverage
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.load_state_machine_spec(tmp_path / "missing.toml")
    bad_toml = tmp_path / "bad.toml"
    bad_toml.write_text("not = [", encoding="utf-8")
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.load_state_machine_spec(bad_toml)

    ok_jsonl = (
        '{"step": 0, "action": "Init", "state": {"locked": false, "count": 0, "mode": "idle"}}\n\n'
        '{"name": "acquire", "attributes": {"locked": "true", "count": "1", "mode": "held"}}\n'
        '{"name": "release", "attributes": {"locked": "false", "count": 1, "mode": "idle"}}\n'
    )
    ok = formal_deep.check_runtime_trace(spec, ok_jsonl)
    assert ok["passed"] is True
    assert ok["steps_checked"] == 3
    assert "trace-check: pass" in formal_deep.format_trace_check_text(ok)

    single_steps = (
        '{"steps":[{"state":{"locked":false,"count":0,"mode":"idle"}},'
        '{"action":"acquire","state":{"locked":true,"count":1,"mode":"held"}}]}'
    )
    assert formal_deep.check_runtime_trace(spec, single_steps)["passed"] is True
    single_trace = '{"trace":[{"state":{"locked":false,"count":0,"mode":"idle"}}]}'
    assert formal_deep.check_runtime_trace(spec, single_trace)["passed"] is True
    single_obj = '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}'
    assert formal_deep.check_runtime_trace(spec, single_obj)["passed"] is True


def test_trace_check_drift_and_invariant_violations(tmp_path: Path) -> None:
    spec_path = tmp_path / "lock.toml"
    spec_path.write_text(LOCK_SPEC, encoding="utf-8")
    spec = formal_deep.load_state_machine_spec(spec_path)

    init_bad = formal_deep.check_runtime_trace(
        spec, '{"action":"Init","state":{"locked":true,"count":0,"mode":"idle"}}'
    )
    assert init_bad["failure_kind"] == "init_mismatch"
    assert "[DRIFT: init_mismatch]" in str(init_bad["mermaid"])
    assert "divergence_step: 0" in formal_deep.format_trace_check_text(init_bad)

    missing_key = formal_deep.check_runtime_trace(
        spec, '{"action":"Init","state":{"locked":false}}'
    )
    assert missing_key["failure_kind"] == "init_mismatch"

    unknown_act = formal_deep.check_runtime_trace(
        spec,
        '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}\n'
        '{"action":"teleport","state":{"locked":false,"count":0,"mode":"idle"}}\n',
    )
    assert unknown_act["failure_kind"] == "unknown_action"

    guard_bad = formal_deep.check_runtime_trace(
        spec,
        '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}\n'
        '{"action":"release","state":{"locked":false,"count":0,"mode":"idle"}}\n',
    )
    assert guard_bad["failure_kind"] == "guard_violation"

    mismatch = formal_deep.check_runtime_trace(
        spec,
        '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}\n'
        '{"action":"acquire","state":{"locked":true,"count":9,"mode":"held"}}\n',
    )
    assert mismatch["failure_kind"] == "state_mismatch"
    assert "expected:" in formal_deep.format_trace_check_text(mismatch)

    multi_action = formal.parse_toml_spec(
        "[init]\nx = 0\n"
        '[[action]]\nname = "go"\nguard = "true"\nupdates = ["x = 1"]\n'
        '[[action]]\nname = "go"\nguard = "true"\nupdates = ["x = 2"]\n'
        '[[invariant]]\nname = "ok"\nexpr = "x <= 2"\n',
        100,
    )
    assert (
        formal_deep.check_runtime_trace(
            multi_action, '{"action":"Init","state":{"x":0}}\n{"action":"go","state":{"x":9}}\n'
        )["failure_kind"]
        == "state_mismatch"
    )
    assert (
        formal_deep.check_runtime_trace(
            multi_action, '{"action":"Init","state":{"x":0}}\n{"action":"go","state":{"x":2}}\n'
        )["passed"]
        is True
    )

    inv_spec = formal.parse_toml_spec(
        '[init]\nx = 0\n[[action]]\nname = "bump"\nguard = "true"\n'
        'updates = ["x = x + 1"]\n[[invariant]]\nname = "cap"\nexpr = "x == 0"\n',
        100,
    )
    inv_fail = formal_deep.check_runtime_trace(
        inv_spec, '{"action":"Init","state":{"x":0}}\n{"action":"bump","state":{"x":1}}\n'
    )
    assert inv_fail["violated_invariant"] == "cap"
    assert "[VIOLATES cap]" in str(inv_fail["mermaid"])

    init_inv_spec = formal.parse_toml_spec(
        '[init]\nx = 5\n[[invariant]]\nname = "small"\nexpr = "x < 2"\n', 100
    )
    assert (
        formal_deep.check_runtime_trace(init_inv_spec, '{"action":"Init","state":{"x":5}}')[
            "violated_invariant"
        ]
        == "small"
    )

    non_bool_inv = formal.parse_toml_spec(
        '[init]\nx = 0\n[[invariant]]\nname = "bad"\nexpr = "x + 1"\n', 100
    )
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.check_runtime_trace(non_bool_inv, '{"action":"Init","state":{"x":0}}')

    non_bool_guard = formal.parse_toml_spec(
        '[init]\nx = 0\n[[action]]\nname = "a"\nguard = "x"\nupdates = ["x = 1"]\n'
        '[[invariant]]\nname = "ok"\nexpr = "true"\n',
        100,
    )
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.check_runtime_trace(
            non_bool_guard, '{"action":"Init","state":{"x":0}}\n{"action":"a","state":{"x":1}}\n'
        )

    coerced_bad_str = formal_deep.check_runtime_trace(
        spec,
        '{"action":"Init","state":{"locked":"weird","count":"nope","mode":"idle"}}\n'
        '{"state":{"locked":false,"count":0,"mode":"idle"}}\n',
    )
    assert coerced_bad_str["failure_kind"] == "init_mismatch"

    for bad_trace in (
        "",
        '{"steps":[]}',
        '{"steps":[1]}',
        '{"action":"Init"}',
        '{"action":"Init","state":123}',
        '{"action":"Init","state":{"count":[]}}',
        "{not json",
    ):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.check_runtime_trace(spec, bad_trace)


def test_policy_engine_exhaustive_equivalence_smt_and_errors(tmp_path: Path) -> None:
    clean = formal_deep.parse_policy_spec(POLICY_SPEC)
    smt_out = tmp_path / "out/policy.smt2"
    rep = formal_deep.verify_policy(clean, solver_cmd="printf 'unsat\\n' # {smt}", smt_out=smt_out)
    assert rep["passed"] is True
    assert rep["combinations_checked"] == 24
    assert "(set-logic QF_UFLIA)" in str(rep["smt_lib2"])
    assert smt_out.is_file()
    assert "policy: pass" in formal_deep.format_policy_text(rep)

    leaky = formal_deep.parse_policy_spec(
        POLICY_SPEC.replace(
            'when = \'role == "member" and same_tenant and action == "read"\'',
            'when = \'role == "member" and action == "read"\'',
        )
    )
    bad = formal_deep.verify_policy(leaky, compare=clean, solver_cmd="printf 'sat\\n'; true")
    assert bad["passed"] is False
    assert bad["equivalence_checked"] is True
    props = {v["property"] for v in bad["violations"]}  # type: ignore[union-attr]
    assert {"tenant_isolation", "refactor_equivalence", "external_smt_solver"} <= props
    assert "[FAIL] tenant_isolation" in formal_deep.format_policy_text(bad)

    single = formal_deep.parse_policy_spec(
        'default = "allow"\n[domains]\nflag = [false, true]\n'
        '[[rule]]\neffect = "deny"\nwhen = "not flag"\n'
        '[[property]]\nname = "p"\nexpr = "allow <=> flag"\n'
    )
    smt_single = formal_deep.render_smt_lib2(single)
    assert "(set-logic QF_UF)" in smt_single
    assert "(assert (not (= allow flag)))" in smt_single

    one_enum = formal_deep.parse_policy_spec(
        '[domains]\nkind = ["only"]\n[[property]]\nname = "p"\nexpr = "not allow"\n'
    )
    assert "(assert (distinct" not in formal_deep.render_smt_lib2(one_enum)

    env: dict[str, formal.ExprValue] = {"a": 6, "b": 2, "ok": True}
    for expr_s in (
        "(a + b) * 2 - 4 / 2 + a % 4 == 16 && a > b && b < a && a >= 6 && b <= 2",
        "ok || false",
        "a != b && -b == -2",
        "(ok => ok) <=> true",
        "~(false) /\\ true \\/ false",
        "a /= b",
        "a == 6 or false",
    ):
        node = formal_deep.parse_policy_expr(expr_s)
        assert formal_deep._expr_to_smt(node)  # noqa: SLF001 # -- direct SMT emitter coverage
        assert formal_deep.eval_policy_expr(node, env) is True
    assert formal_deep._expr_to_smt(formal_deep.PolicyNode("lit", -3)) == "(- 3)"  # noqa: SLF001


def test_policy_engine_validation_and_smt_edge_cases() -> None:
    env: dict[str, formal.ExprValue] = {"a": 6, "b": 2, "ok": True}
    for bad_expr in ("", "@", "(a", "a 1", ")", "a +"):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.parse_policy_expr(bad_expr)
    for bad_eval in ("missing", "a / 0", "a % 0", "ok + 1", "a && true"):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.eval_policy_expr(formal_deep.parse_policy_expr(bad_eval), env)
    for bad_pol in (
        "not = [",
        'default = "maybe"\n[domains]\nx = [true]\n',
        'default = "deny"\n',
        "[domains]\n",
        "[domains]\nx = 1\n",
        "[domains]\nx = []\n",
        "[domains]\nx = [1.5]\n",
        'rule = "bad"\n[domains]\nx = [true]\n',
        "rule = [1]\n[domains]\nx = [true]\n",
        '[domains]\nx = [true]\n[[rule]]\nname = "r"\nwhen = ""\n',
        'property = "bad"\n[domains]\nx = [true]\n',
        "property = [1]\n[domains]\nx = [true]\n",
        '[domains]\nx = [true]\n[[property]]\nname = "p"\nexpr = ""\n',
    ):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.parse_policy_spec(bad_pol)
    no_prop = formal_deep.parse_policy_spec("[domains]\nx = [true]\n")
    assert "(check-sat)" in formal_deep.render_smt_lib2(no_prop)
    extra_lit = formal_deep.parse_policy_spec(
        '[domains]\nkind = ["solo"]\n'
        '[[rule]]\neffect = "allow"\nwhen = \'kind == "extra"\'\n'
        '[[property]]\nname = "p"\nexpr = "not allow"\n'
    )
    assert "str_extra" in formal_deep.render_smt_lib2(extra_lit)
    other_dom = formal_deep.parse_policy_spec("[domains]\ny = [true]\n")
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.verify_policy(no_prop)
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.verify_policy(no_prop, compare=other_dom)


def test_refine_lockstep_shrinking_and_oracles(tmp_path: Path) -> None:
    spec = formal.parse_toml_spec(LOCK_SPEC, 500)
    ok = formal_deep.run_refinement(spec, model_name="lock", seeds=4, steps=10)
    assert ok["passed"] is True
    assert "refine: pass" in formal_deep.format_refine_text(ok)

    fail = formal_deep.run_refinement(
        spec, model_name="---", exact_seed=7, steps=16, inject_drift="release"
    )
    assert fail["passed"] is False
    assert fail["failing_seed"] == 7
    assert fail["minimal_actions"] == ["acquire", "release"]
    assert "DRIFT: refinement_divergence" in str(fail["mermaid"])
    assert "def test_refine_counterexample_model" in str(fail["regression_test"])
    assert "SEED=7" in formal_deep.format_refine_text(fail)

    oracle_script = tmp_path / "oracle.py"
    oracle_script.write_text(
        "import json, sys\n"
        "data = json.loads(open(sys.argv[1], encoding='utf-8').read())\n"
        "st = {'locked': False, 'count': 0, 'mode': 'idle'}\n"
        "out = [dict(st)]\n"
        "for a in data['actions']:\n"
        "    if a == 'acquire':\n"
        "        st['locked'] = True; st['count'] += 1; st['mode'] = 'held'\n"
        "    elif a == 'release':\n"
        "        st['locked'] = False; st['mode'] = 'broken' if st['count'] >= 2 else 'idle'\n"
        "    out.append(dict(st))\n"
        "print(json.dumps({'states': out}))\n",
        encoding="utf-8",
    )
    ext_fail = formal_deep.run_refinement(
        spec,
        model_name="lock",
        exact_seed=3,
        steps=16,
        impl_cmd=f"{sys.executable} {oracle_script} {{input}}",
    )
    assert ext_fail["passed"] is False
    assert ext_fail["minimal_actions"] == ["acquire", "release", "acquire", "release"]

    short_oracle = (
        f"{sys.executable} -c "
        '\'import json; print(json.dumps([{"locked":False,"count":0,"mode":"idle"}]))\''
    )
    short_fail = formal_deep.run_refinement(
        spec, model_name="lock", exact_seed=1, steps=2, impl_cmd=short_oracle
    )
    assert short_fail["passed"] is False
    assert short_fail["observed_state"] is None


def test_refine_errors_shrinking_and_state_corruption() -> None:
    spec = formal.parse_toml_spec(LOCK_SPEC, 500)
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.run_refinement(spec, seeds=0)
    with pytest.raises(formal_deep.FormalDeepError):
        formal_deep.run_refinement(spec, exact_seed=1, steps=2, impl_cmd="exit 1")
    for bad_json in ("not-json", "{}", "[1]"):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.run_refinement(
                spec,
                exact_seed=1,
                steps=2,
                impl_cmd=f'{sys.executable} -c "print({bad_json!r})"',
            )

    shrink_spec = formal.parse_toml_spec(
        "[init]\nlocked = false\ncount = 0\n"
        '[[action]]\nname = "noop"\nguard = "true"\nupdates = ["count = count"]\n'
        '[[action]]\nname = "acquire"\nguard = "locked == false && count < 4"\n'
        'updates = ["locked = true", "count = count + 1"]\n'
        '[[action]]\nname = "release"\nguard = "locked == true"\nupdates = ["locked = false"]\n'
        '[[invariant]]\nname = "cap"\nexpr = "count <= 4"\n',
        500,
    )
    shrunk = formal_deep.run_refinement(
        shrink_spec, model_name="shrink", exact_seed=7, steps=20, inject_drift="release"
    )
    assert shrunk["passed"] is False
    assert shrunk["minimal_actions"] == ["acquire", "release"]
    bool_state: dict[str, formal.ExprValue] = {"flag": False}
    formal_deep._corrupt_state(bool_state)  # noqa: SLF001 # -- direct bool branch coverage
    assert bool_state == {"flag": True}

    no_act = formal.parse_toml_spec(
        '[init]\nx = "a"\n[[invariant]]\nname = "i"\nexpr = "true"\n', 10
    )
    assert formal_deep.run_refinement(no_act, seeds=1, steps=3)["passed"] is True

    empty_s: dict[str, formal.ExprValue] = {}
    formal_deep._corrupt_state(empty_s)  # noqa: SLF001
    int_s: dict[str, formal.ExprValue] = {"n": 1}
    formal_deep._corrupt_state(int_s)  # noqa: SLF001
    assert int_s["n"] == 100
    str_s: dict[str, formal.ExprValue] = {"s": "v"}
    formal_deep._corrupt_state(str_s)  # noqa: SLF001
    assert str_s["s"] == "v_drift"
    assert formal_deep._simulate_model(spec, ["release"]) is None  # noqa: SLF001


def test_conservation_exact_arithmetic_and_invariants() -> None:
    clean_toml = (
        "[accounts]\n"
        "alice = { balance = 5000, non_negative = true, nonce = 0 }\n"
        "bob = 1000\n\n"
        '[[tx]]\nid = "tx-1"\naccount = "alice"\nnonce = 1\n'
        "expected_exact = 2500\nbooked_minor_units = 2500\n"
        'entries = [{ account = "alice", delta = -2500 }, { account = "bob", delta = 2500 }]\n'
    )
    ok = formal_deep.check_conservation(clean_toml)
    assert ok["passed"] is True
    assert ok["total_supply"] == "6000"
    assert "conservation: pass" in formal_deep.format_conservation_text(ok)

    leak_toml = (
        "[accounts]\nalice = 5000\nbob = 0\n"
        '[[tx]]\nid = "tx-leak"\nexpected_exact = "1000/3"\nbooked_minor_units = 333\n'
        'entries = [{ account = "alice", delta = -333 }, { account = "bob", delta = 333 }]\n'
    )
    leak = formal_deep.check_conservation(leak_toml)
    assert leak["violation_kind"] == "conservation-leak"
    assert leak["drift"] == "1/3"
    assert "tx=tx-leak" in formal_deep.format_conservation_text(leak)

    nonce_bad = (
        "[accounts]\nalice = 5000\n"
        '[[tx]]\nid = "tx-skip"\naccount = "alice"\nnonce = 3\n'
        'entries = [{ account = "alice", delta = -10 }, { account = "bob", delta = 10 }]\n'
    )
    assert formal_deep.check_conservation(nonce_bad)["violation_kind"] == "nonce_violation"

    imbalance = (
        "[accounts]\nalice = 5000\n"
        '[[tx]]\nid = "tx-unbal"\n'
        'entries = [{ account = "alice", delta = -100 }, { account = "bob", delta = 90 }]\n'
    )
    assert formal_deep.check_conservation(imbalance)["violation_kind"] == "double_entry_imbalance"

    unauth_mint = (
        "[accounts]\nalice = 0\n"
        '[[tx]]\nid = "tx-mint"\nkind = "mint"\nentries = [{ account = "alice", delta = 100 }]\n'
    )
    assert (
        formal_deep.check_conservation(unauth_mint)["violation_kind"]
        == "unauthorized_supply_change"
    )
    assert formal_deep.check_conservation("allow_mint_burn = true\n" + unauth_mint)["passed"]

    neg_bal = (
        "[accounts]\nalice = { balance = 50, non_negative = true }\nbob = 0\n"
        '[[tx]]\nid = "tx-neg"\n'
        'entries = [{ account = "alice", delta = -100 }, { account = "bob", delta = 100 }]\n'
    )
    assert formal_deep.check_conservation(neg_bal)["violation_kind"] == "negative_balance"

    for float_case in (
        "[accounts]\nalice = 10\n[[tx]]\nexpected_exact = 1.5\nentries = []\n",
        "[accounts]\nalice = 10\n[[tx]]\nbooked_minor_units = 1.5\nentries = []\n",
        '[accounts]\nalice = 10\n[[tx]]\nentries = [{ account = "alice", delta = 1.5 }]\n',
    ):
        assert formal_deep.check_conservation(float_case)["violation_kind"] == "conservation-leak"

    jsonl_ledger = (
        '{"type":"init","allow_mint_burn":true,"accounts":'
        '{"alice":{"balance":100,"non_negative":true,"nonce":0},"bob":50}}\n\n'
        '{"id":"j1","account":"alice","nonce":1,"expected_exact":"50",'
        '"booked_minor_units":"50","entries":'
        '[{"account":"alice","delta":-50},{"account":"bob","delta":50}]}\n'
        '{"id":"j2","kind":"burn","expected_exact":10,"entries":[{"account":"bob","delta":-10}]}\n'
    )
    jrep = formal_deep.check_conservation(jsonl_ledger, is_jsonl=True)
    assert jrep["violation_kind"] == "conservation-leak"
    assert (
        formal_deep.check_conservation(
            '{"type":"init"}\n{"expected_exact":true,"entries":[]}\n', is_jsonl=True
        )["passed"]
        is True
    )
    assert formal_deep._parse_rational([]) == (None, None)  # noqa: SLF001

    extra = '{"entries":[{"account":"alice","delta":-10},{"account":"bob","delta":10}]}\n'
    assert (
        formal_deep.check_conservation(clean_toml, extra_tx_jsonl=extra)["transactions_checked"]
        == 2
    )

    for bad_toml in (
        "not = [",
        "[accounts]\na = { non_negative = true }\n",
        "[accounts]\na = { balance = 1.5 }\n",
        "[accounts]\na = 1.5\n",
        '[accounts]\na = "bad"\n',
        "[accounts]\na = true\n",
        "tx = 1\n",
        "tx = [1]\n",
        '[[tx]]\nid = "t"\n',
        "[[tx]]\nentries = [1]\n",
        '[[tx]]\nexpected_exact = "1/0"\nentries = []\n',
        '[[tx]]\nentries = [{ account = "a", delta = [] }]\n',
    ):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.check_conservation(bad_toml)
    for bad_jsonl in ("{bad", "123"):
        with pytest.raises(formal_deep.FormalDeepError):
            formal_deep.check_conservation(bad_jsonl, is_jsonl=True)


def test_formal_deep_cli_dispatch_and_cache(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    spec_path = tmp_path / "lock.toml"
    spec_path.write_text(LOCK_SPEC, encoding="utf-8")
    trace_path = tmp_path / "trace.jsonl"
    trace_path.write_text(
        '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}\n'
        '{"action":"acquire","state":{"locked":true,"count":1,"mode":"held"}}\n',
        encoding="utf-8",
    )
    mmd_out = tmp_path / "out/t.mmd"
    assert (
        formal.main(
            [
                "formal.py",
                "trace-check",
                "--offline",
                "--spec",
                str(spec_path),
                "--trace",
                str(trace_path),
                "--out-mermaid",
                str(mmd_out),
                "--record-root",
                str(tmp_path),
                "--json",
            ]
        )
        == 0
    )
    assert json.loads(capsys.readouterr().out)["passed"] is True
    assert mmd_out.is_file()

    pol_path = tmp_path / "policy.toml"
    pol_path.write_text(POLICY_SPEC, encoding="utf-8")
    assert (
        formal.main(
            [
                "formal.py",
                "policy",
                "--offline",
                "--spec",
                str(pol_path),
                "--compare",
                str(pol_path),
                "--record-root",
                str(tmp_path),
            ]
        )
        == 0
    )
    assert "policy: pass" in capsys.readouterr().out

    stub_out = tmp_path / "out/test_ref.py"
    assert (
        formal.main(
            [
                "formal.py",
                "refine",
                "--offline",
                "--spec",
                str(spec_path),
                "--seed",
                "5",
                "--steps",
                "8",
                "--inject-drift",
                "release",
                "--out-test",
                str(stub_out),
                "--record-root",
                str(tmp_path),
            ]
        )
        == 1
    )
    assert "SEED=5" in capsys.readouterr().out
    assert stub_out.is_file()

    ledger_path = tmp_path / "ledger.toml"
    ledger_path.write_text(
        "[accounts]\na = 100\nb = 0\n"
        '[[tx]]\nid = "t1"\n'
        'entries = [{account = "a", delta = -50}, {account = "b", delta = 50}]\n',
        encoding="utf-8",
    )
    extra_tx = tmp_path / "extra.jsonl"
    extra_tx.write_text(
        '{"id":"t2","entries":[{"account":"a","delta":-10},{"account":"b","delta":10}]}\n',
        encoding="utf-8",
    )
    assert (
        formal.main(
            [
                "formal.py",
                "conservation",
                "--offline",
                "--spec",
                str(ledger_path),
                "--tx",
                str(extra_tx),
                "--record-root",
                str(tmp_path),
                "--json",
            ]
        )
        == 0
    )
    assert json.loads(capsys.readouterr().out)["transactions_checked"] == 2

    cache = formal_deep.load_deep_cache(tmp_path)
    assert set(cache) == {
        "trace-check:lock",
        "policy:policy",
        "refine:lock",
        "conservation:ledger",
    }
    (tmp_path / formal_deep.DEEP_CACHE_PATH).write_text("{bad", encoding="utf-8")
    assert formal_deep.load_deep_cache(tmp_path) == {}
    (tmp_path / formal_deep.DEEP_CACHE_PATH).write_text("{}", encoding="utf-8")
    assert formal_deep.load_deep_cache(tmp_path) == {}


def test_formal_deep_cli_errors_and_native_delegation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    pol_path = tmp_path / "policy.toml"
    pol_path.write_text(POLICY_SPEC, encoding="utf-8")
    assert (
        formal_deep.main(
            ["formal_deep.py", "conservation", "--offline", "--spec", str(tmp_path / "missing")]
        )
        == 1
    )
    assert "formal conservation:" in capsys.readouterr().err

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    assert formal_deep.main(["formal_deep.py", "policy", "--spec", str(pol_path)]) == 0
    spec_path = tmp_path / "lock.toml"
    spec_path.write_text(LOCK_SPEC, encoding="utf-8")
    trace_path = tmp_path / "trace.jsonl"
    trace_path.write_text(
        '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}\n', encoding="utf-8"
    )
    assert (
        formal_deep.main(
            ["formal_deep.py", "trace-check", "--spec", str(spec_path), "--trace", str(trace_path)]
        )
        == 0
    )
    assert (
        formal_deep.main(
            ["formal_deep.py", "refine", "--spec", str(spec_path), "--seeds", "1", "--steps", "2"]
        )
        == 0
    )
    capsys.readouterr()

    def fake_native(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="native-deep\n", stderr="w\n")

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: Path("/fake/ratchet"))
    monkeypatch.setattr(subprocess, "run", fake_native)
    assert formal_deep.main(["formal_deep.py", "policy", "--spec", str(pol_path)]) == 0
    cap = capsys.readouterr()
    assert (cap.out, cap.err) == ("native-deep\n", "w\n")

    def fake_quiet(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="", stderr="")

    monkeypatch.setattr(subprocess, "run", fake_quiet)
    assert formal_deep.main(["formal_deep.py", "policy", "--spec", str(pol_path)]) == 0


def test_native_rust_and_python_parity_for_all_four_deep_engines(tmp_path: Path) -> None:
    native = _native_bin()
    if native is None:
        return

    spec_path = tmp_path / "lock.toml"
    spec_path.write_text(LOCK_SPEC, encoding="utf-8")
    bad_trace = tmp_path / "bad.jsonl"
    bad_trace.write_text(
        '{"action":"Init","state":{"locked":false,"count":0,"mode":"idle"}}\n'
        '{"action":"release","state":{"locked":false,"count":0,"mode":"idle"}}\n',
        encoding="utf-8",
    )
    rust_tc = subprocess.run(  # noqa: S603
        [
            str(native),
            "formal",
            "trace-check",
            "--spec",
            str(spec_path),
            "--trace",
            str(bad_trace),
            "--json",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    py_tc = formal_deep.check_runtime_trace(
        formal_deep.load_state_machine_spec(spec_path), bad_trace.read_text(encoding="utf-8")
    )
    assert rust_tc.returncode == 1
    rust_tc_json = json.loads(rust_tc.stdout)
    assert (
        rust_tc_json["passed"],
        rust_tc_json["failure_kind"],
        rust_tc_json["divergence_step"],
    ) == (
        py_tc["passed"],
        py_tc["failure_kind"],
        py_tc["divergence_step"],
    )

    pol_path = tmp_path / "leaky.toml"
    pol_path.write_text(
        POLICY_SPEC.replace(
            'when = \'role == "member" and same_tenant and action == "read"\'',
            'when = \'role == "member" and action == "read"\'',
        ),
        encoding="utf-8",
    )
    rust_pol = subprocess.run(  # noqa: S603
        [str(native), "formal", "policy", "--spec", str(pol_path), "--json"],
        capture_output=True,
        text=True,
        check=False,
    )
    py_pol = formal_deep.verify_policy(
        formal_deep.parse_policy_spec(pol_path.read_text(encoding="utf-8"))
    )
    assert rust_pol.returncode == 1
    rust_pol_json = json.loads(rust_pol.stdout)
    assert rust_pol_json["combinations_checked"] == py_pol["combinations_checked"]
    assert rust_pol_json["violations"][0]["property"] == py_pol["violations"][0]["property"]  # type: ignore[index]

    rust_ref = subprocess.run(  # noqa: S603
        [
            str(native),
            "formal",
            "refine",
            "--spec",
            str(spec_path),
            "--seed",
            "7",
            "--steps",
            "16",
            "--inject-drift",
            "release",
            "--json",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    py_ref = formal_deep.run_refinement(
        formal_deep.load_state_machine_spec(spec_path),
        model_name="lock",
        exact_seed=7,
        steps=16,
        inject_drift="release",
    )
    assert rust_ref.returncode == 1
    rust_ref_json = json.loads(rust_ref.stdout)
    assert rust_ref_json["minimal_actions"] == py_ref["minimal_actions"]
    assert rust_ref_json["divergence_step"] == py_ref["divergence_step"]

    ledger_path = tmp_path / "leak.toml"
    ledger_path.write_text(
        "[accounts]\nalice = 5000\nbob = 0\n"
        '[[tx]]\nid = "tx-1"\nexpected_exact = "1000/3"\nbooked_minor_units = 333\n'
        'entries = [{account = "alice", delta = -333}, {account = "bob", delta = 333}]\n',
        encoding="utf-8",
    )
    rust_cons = subprocess.run(  # noqa: S603
        [str(native), "formal", "conservation", "--spec", str(ledger_path), "--json"],
        capture_output=True,
        text=True,
        check=False,
    )
    py_cons = formal_deep.check_conservation(ledger_path.read_text(encoding="utf-8"))
    assert rust_cons.returncode == 1
    rust_cons_json = json.loads(rust_cons.stdout)
    assert (
        rust_cons_json["violation_kind"],
        rust_cons_json["expected"],
        rust_cons_json["actual"],
        rust_cons_json["drift"],
    ) == (py_cons["violation_kind"], py_cons["expected"], py_cons["actual"], py_cons["drift"])
