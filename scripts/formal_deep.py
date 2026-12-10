#!/usr/bin/env python3
from __future__ import annotations

import argparse
import itertools
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path
from typing import TYPE_CHECKING, cast

import dst
import formal
import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

DEEP_CACHE_PATH = Path(".ratchet/formal-deep-cache.json")

POL_TOKEN_RE = re.compile(
    r"\s*(?:"
    r"(?P<op><=>|=>|\|\||\\/|&&|/\\|/=|!=|==|<=|>=|[()+\-*/%~!=<>])"
    r'|"(?P<str>[^"]*)"'
    r"|(?P<int>\d+)"
    r"|(?P<ident>[A-Za-z_][A-Za-z0-9_]*)"
    r"|(?P<bad>.)"
    r")"
)


class FormalDeepError(ValueError):
    pass


def _state_str_map(state: Mapping[str, formal.ExprValue]) -> dict[str, str]:
    return {
        k: (str(v).lower() if isinstance(v, bool) else str(v)) for k, v in sorted(state.items())
    }


def _format_state_label(state: Mapping[str, str]) -> str:
    return ", ".join(f"{k}={v}" for k, v in sorted(state.items()))


def render_drift_mermaid(steps: Sequence[Mapping[str, object]], badge: str | None = None) -> str:
    lines = ["stateDiagram-v2"]
    last_idx = len(steps) - 1
    for idx, step in enumerate(steps):
        node = f"S{idx}"
        state = cast("dict[str, str]", step["state"])
        summary = _format_state_label(state).replace('"', "'")
        suffix = f" [{badge}]" if idx == last_idx and badge else ""
        lines.append(f'    state "{node}: {summary}{suffix}" as {node}')
        if idx == 0:
            lines.append(f"    [*] --> {node}: {step['action']}")
        else:
            lines.append(f"    S{idx - 1} --> {node}: {step['action']}")
    if steps:
        lines.append(f"    S{last_idx} --> [*]")
    return "\n".join(lines) + "\n"


def _collect_state_defs(text: str) -> dict[str, str]:
    defs: dict[str, str] = {}
    current: str | None = None
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith(
            ("\\*", "----", "====", "EXTENDS ", "VARIABLES ", "VARIABLE ")
        ):
            continue
        if "==" in line:
            lhs, rhs = line.split("==", 1)
            name = lhs.strip()
            defs[name] = rhs.strip()
            current = name
        elif current is not None:
            defs[current] = f"{defs[current]} {line}"
    return defs


def _parse_text_action(act_name: str, body: str) -> dict[str, object]:
    guards: list[str] = []
    updates: list[tuple[str, str]] = []
    for clause in body.split("/\\"):
        cleaned = clause.strip()
        if not cleaned:
            continue
        if "=" in cleaned and cleaned.split("=", 1)[0].strip().endswith("'"):
            lhs, rhs = cleaned.split("=", 1)
            updates.append((lhs.strip().rstrip("'").strip(), rhs.strip()))
        else:
            guards.append(cleaned)
    return {
        "name": act_name,
        "guard": " && ".join(guards) if guards else "true",
        "updates": updates,
    }


def parse_text_state_spec(text: str, max_states: int = 10_000) -> dict[str, object]:
    defs = _collect_state_defs(text)
    if "Init" not in defs or "Next" not in defs:
        msg = "state-machine text spec missing Init or Next definition"
        raise FormalDeepError(msg)
    init: dict[str, formal.ExprValue] = {}
    for clause in defs["Init"].split("/\\"):
        cleaned = clause.strip()
        if not cleaned:
            continue
        if "=" not in cleaned:
            msg = f"malformed Init assignment '{cleaned}'"
            raise FormalDeepError(msg)
        lhs, rhs = cleaned.split("=", 1)
        init[lhs.strip()] = formal.eval_expr(rhs.strip(), {})
    actions: list[dict[str, object]] = []
    for raw_act in defs["Next"].split("\\/"):
        act_name = raw_act.strip()
        if not act_name:
            continue
        if act_name not in defs:
            msg = f"Next references undefined action '{act_name}'"
            raise FormalDeepError(msg)
        actions.append(_parse_text_action(act_name, defs[act_name]))
    invariants = [(name, body) for name, body in defs.items() if name.startswith(("Inv", "Safety"))]
    if not invariants:
        msg = "state-machine text spec missing Inv* or Safety* invariant"
        raise FormalDeepError(msg)
    return {
        "max_states": max_states,
        "init": init,
        "actions": actions,
        "invariants": invariants,
    }


def load_state_machine_spec(path: Path) -> dict[str, object]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        msg = f"cannot read formal spec {path}: {exc}"
        raise FormalDeepError(msg) from exc
    if path.suffix.lower() == ".tla":
        return parse_text_state_spec(text)
    try:
        return formal.parse_toml_spec(text, 10_000)
    except formal.FormalError as exc:
        msg = str(exc)
        raise FormalDeepError(msg) from exc


def _coerce_json_value(raw: object, hint: formal.ExprValue | None) -> formal.ExprValue:
    if isinstance(raw, (bool, int)):
        return raw
    if isinstance(raw, str):
        if isinstance(hint, bool) and raw in {"true", "TRUE", "false", "FALSE"}:
            return raw in {"true", "TRUE"}
        if isinstance(hint, int) and not isinstance(hint, bool):
            try:
                return int(raw)
            except ValueError:
                return raw
        return raw
    msg = f"unsupported state value {raw!r}"
    raise FormalDeepError(msg)


def _parse_trace_step(
    item: object, idx: int, init: Mapping[str, formal.ExprValue]
) -> tuple[str, dict[str, formal.ExprValue]]:
    if not isinstance(item, dict):
        msg = f"trace step {idx} must be a JSON object"
        raise FormalDeepError(msg)
    raw_action = item.get("action") or item.get("name")
    action = str(raw_action) if raw_action is not None else ("Init" if idx == 0 else f"step_{idx}")
    raw_state = item.get("state") if "state" in item else item.get("attributes")
    if not isinstance(raw_state, dict):
        msg = f"trace step {idx} missing 'state' or 'attributes' object"
        raise FormalDeepError(msg)
    state = {str(k): _coerce_json_value(v, init.get(str(k))) for k, v in raw_state.items()}
    return action, state


def _parse_runtime_trace(
    text: str, init: Mapping[str, formal.ExprValue]
) -> list[tuple[str, dict[str, formal.ExprValue]]]:
    stripped = text.strip()
    if not stripped:
        msg = "runtime trace is empty"
        raise FormalDeepError(msg)
    try:
        single = json.loads(stripped)
    except ValueError:
        single = None
    if isinstance(single, dict):
        raw_steps = (
            single.get("steps")
            if "steps" in single
            else (single.get("trace") if "trace" in single else single.get("states"))
        )
        if raw_steps is not None:
            if not isinstance(raw_steps, list) or not raw_steps:
                msg = "trace contains zero steps"
                raise FormalDeepError(msg)
            return [_parse_trace_step(item, idx, init) for idx, item in enumerate(raw_steps)]
        return [_parse_trace_step(single, 0, init)]
    steps: list[tuple[str, dict[str, formal.ExprValue]]] = []
    for line_no, raw_line in enumerate(stripped.splitlines(), start=1):
        line = raw_line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except ValueError as exc:
            msg = f"line {line_no}: {exc}"
            raise FormalDeepError(msg) from exc
        steps.append(_parse_trace_step(obj, len(steps), init))
    return steps


def _states_equal(
    expected: Mapping[str, formal.ExprValue],
    observed: Mapping[str, formal.ExprValue],
    init_vars: Mapping[str, formal.ExprValue],
) -> bool:
    for key in init_vars:
        if key not in observed or key not in expected:
            return False
        if expected[key] != observed[key] or type(expected[key]) is not type(observed[key]):
            return False
    return True


def _apply_action(
    action: Mapping[str, object], state: Mapping[str, formal.ExprValue]
) -> dict[str, formal.ExprValue]:
    nxt = dict(state)
    for var, rhs in cast("list[tuple[str, str]]", action["updates"]):
        nxt[var] = formal.eval_expr(rhs, state)
    return nxt


def _check_spec_invariants(
    invariants: Sequence[tuple[str, str]], state: Mapping[str, formal.ExprValue]
) -> str | None:
    for name, expr in invariants:
        val = formal.eval_expr(expr, state)
        if not isinstance(val, bool):
            msg = f"{name}: expected boolean, got {val!r}"
            raise FormalDeepError(msg)
        if not val:
            return name
    return None


def _trace_fail(  # noqa: PLR0913 # -- structured trace drift payload
    steps: Sequence[Mapping[str, object]],
    *,
    step_idx: int,
    kind: str,
    violated_invariant: str | None = None,
    expected_state: dict[str, str] | None = None,
    observed_state: dict[str, str] | None = None,
    detail: str,
) -> dict[str, object]:
    badge = f"VIOLATES {violated_invariant}" if violated_invariant else f"DRIFT: {kind}"
    return {
        "passed": False,
        "steps_checked": len(steps),
        "divergence_step": step_idx,
        "failure_kind": kind,
        "violated_invariant": violated_invariant,
        "expected_state": expected_state,
        "observed_state": observed_state,
        "detail": detail,
        "mermaid": render_drift_mermaid(steps, badge=badge),
    }


def _check_trace_transition(  # noqa: PLR0913 # -- transition step verification inputs
    *,
    spec: Mapping[str, object],
    idx: int,
    prev_state: Mapping[str, formal.ExprValue],
    action_name: str,
    next_state: Mapping[str, formal.ExprValue],
    rendered: Sequence[Mapping[str, object]],
) -> dict[str, object] | None:
    init = cast("dict[str, formal.ExprValue]", spec["init"])
    actions = cast("list[dict[str, object]]", spec["actions"])
    invariants = cast("list[tuple[str, str]]", spec["invariants"])
    matching = [act for act in actions if act["name"] == action_name]
    if not matching:
        return _trace_fail(
            rendered,
            step_idx=idx,
            kind="unknown_action",
            observed_state=_state_str_map(next_state),
            detail=f"step {idx}: action '{action_name}' is not declared in formal spec",
        )
    enabled: list[dict[str, object]] = []
    for act in matching:
        gv = formal.eval_expr(str(act["guard"]), prev_state)
        if not isinstance(gv, bool):
            msg = f"{act['name']}: guard did not evaluate to bool"
            raise FormalDeepError(msg)
        if gv:
            enabled.append(act)
    if not enabled:
        return _trace_fail(
            rendered,
            step_idx=idx,
            kind="guard_violation",
            observed_state=_state_str_map(next_state),
            detail=f"step {idx}: guard for action '{action_name}' did not hold in step {idx - 1}",
        )
    first_expected: dict[str, formal.ExprValue] | None = None
    for act in enabled:
        expected = _apply_action(act, prev_state)
        if _states_equal(expected, next_state, init):
            if (inv := _check_spec_invariants(invariants, next_state)) is not None:
                return _trace_fail(
                    rendered,
                    step_idx=idx,
                    kind="invariant_violation",
                    violated_invariant=inv,
                    observed_state=_state_str_map(next_state),
                    detail=f"step {idx} after '{action_name}' violates invariant '{inv}'",
                )
            return None
        if first_expected is None:
            first_expected = expected
    exp_map = _state_str_map(first_expected or {})
    obs_map = _state_str_map(next_state)
    return _trace_fail(
        rendered,
        step_idx=idx,
        kind="state_mismatch",
        expected_state=exp_map,
        observed_state=obs_map,
        detail=(
            f"step {idx} after '{action_name}': expected ({_format_state_label(exp_map)}),"
            f" observed ({_format_state_label(obs_map)})"
        ),
    )


def check_runtime_trace(spec: Mapping[str, object], trace_text: str) -> dict[str, object]:
    init = cast("dict[str, formal.ExprValue]", spec["init"])
    invariants = cast("list[tuple[str, str]]", spec["invariants"])
    parsed = _parse_runtime_trace(trace_text, init)
    rendered: list[dict[str, object]] = []
    init_action, init_state = parsed[0]
    rendered.append({"step": 0, "action": init_action, "state": _state_str_map(init_state)})
    if not _states_equal(init, init_state, init):
        exp = _state_str_map(init)
        obs = _state_str_map(init_state)
        return _trace_fail(
            rendered,
            step_idx=0,
            kind="init_mismatch",
            expected_state=exp,
            observed_state=obs,
            detail=(
                f"step 0 violates Init: expected ({_format_state_label(exp)}),"
                f" observed ({_format_state_label(obs)})"
            ),
        )
    if (inv := _check_spec_invariants(invariants, init_state)) is not None:
        return _trace_fail(
            rendered,
            step_idx=0,
            kind="invariant_violation",
            violated_invariant=inv,
            observed_state=_state_str_map(init_state),
            detail=f"step 0 violates invariant '{inv}'",
        )
    for idx in range(1, len(parsed)):
        prev_state = parsed[idx - 1][1]
        act_name, next_state = parsed[idx]
        rendered.append({"step": idx, "action": act_name, "state": _state_str_map(next_state)})
        fail = _check_trace_transition(
            spec=spec,
            idx=idx,
            prev_state=prev_state,
            action_name=act_name,
            next_state=next_state,
            rendered=rendered,
        )
        if fail is not None:
            return fail
    return {
        "passed": True,
        "steps_checked": len(rendered),
        "divergence_step": None,
        "failure_kind": None,
        "violated_invariant": None,
        "expected_state": None,
        "observed_state": None,
        "detail": (
            f"all {len(rendered)} runtime step(s) conformed to formal spec"
            f" and {len(invariants)} invariant(s)"
        ),
        "mermaid": render_drift_mermaid(rendered),
    }


def format_trace_check_text(report: Mapping[str, object]) -> str:
    status = "pass" if report["passed"] else "fail"
    lines = [
        f"ratchet formal trace-check: {status} (steps={report['steps_checked']})",
        f"  detail: {report['detail']}",
    ]
    if report["divergence_step"] is not None:
        lines.append(f"  divergence_step: {report['divergence_step']}")
    if isinstance(report.get("expected_state"), dict):
        lines.append(
            f"  expected: {_format_state_label(cast('dict[str, str]', report['expected_state']))}"
        )
    if isinstance(report.get("observed_state"), dict):
        lines.append(
            f"  observed: {_format_state_label(cast('dict[str, str]', report['observed_state']))}"
        )
    if not report["passed"]:
        lines.append(f"```mermaid\n{report['mermaid']}```")
    return "\n".join(lines) + "\n"


@dataclass(frozen=True)
class PolicyNode:
    kind: str
    value: object
    left: PolicyNode | None = None
    right: PolicyNode | None = None


_POL_WORD_MAP: dict[str, tuple[str, formal.ExprValue]] = {
    "true": ("bool", True),
    "TRUE": ("bool", True),
    "false": ("bool", False),
    "FALSE": ("bool", False),
    "and": ("op", "&&"),
    "or": ("op", "||"),
    "not": ("op", "!"),
}


def _tokenize_policy(expr: str) -> list[tuple[str, formal.ExprValue]]:
    tokens: list[tuple[str, formal.ExprValue]] = []
    pos = 0
    while pos < len(expr):
        match = POL_TOKEN_RE.match(expr, pos)
        if match is None:  # pragma: no cover # -- regex matches any character
            break
        pos = match.end()
        if match.group("bad") is not None:
            msg = f"unexpected token '{match.group('bad')}' in policy expr"
            raise FormalDeepError(msg)
        if (op := match.group("op")) is not None:
            norm = {"\\/": "||", "/\\": "&&", "/=": "!=", "~": "!", "=": "=="}.get(op, op)
            tokens.append(("op", norm))
        elif (sval := match.group("str")) is not None:
            tokens.append(("str", sval))
        elif (ival := match.group("int")) is not None:
            tokens.append(("int", int(ival)))
        else:
            word = match.group("ident")
            tokens.append(_POL_WORD_MAP.get(word, ("ident", word)))
    if not tokens:
        msg = "empty policy expression"
        raise FormalDeepError(msg)
    return tokens


class _PolicyParser:
    def __init__(self, tokens: Sequence[tuple[str, formal.ExprValue]]) -> None:
        self._tokens = tokens
        self.pos = 0

    def _peek(self) -> tuple[str, formal.ExprValue] | None:
        return self._tokens[self.pos] if self.pos < len(self._tokens) else None

    def parse_iff(self) -> PolicyNode:
        left = self.parse_implies()
        while self._peek() == ("op", "<=>"):
            self.pos += 1
            left = PolicyNode("bin", "<=>", left, self.parse_implies())
        return left

    def parse_implies(self) -> PolicyNode:
        left = self.parse_or()
        if self._peek() == ("op", "=>"):
            self.pos += 1
            return PolicyNode("bin", "=>", left, self.parse_implies())
        return left

    def parse_or(self) -> PolicyNode:
        left = self.parse_and()
        while self._peek() == ("op", "||"):
            self.pos += 1
            left = PolicyNode("bin", "||", left, self.parse_and())
        return left

    def parse_and(self) -> PolicyNode:
        left = self.parse_cmp()
        while self._peek() == ("op", "&&"):
            self.pos += 1
            left = PolicyNode("bin", "&&", left, self.parse_cmp())
        return left

    def parse_cmp(self) -> PolicyNode:
        left = self.parse_add()
        tok = self._peek()
        if tok is not None and tok[0] == "op" and tok[1] in {"==", "!=", "<", "<=", ">", ">="}:
            self.pos += 1
            return PolicyNode("bin", str(tok[1]), left, self.parse_add())
        return left

    def parse_add(self) -> PolicyNode:
        left = self.parse_mul()
        while (tok := self._peek()) in {("op", "+"), ("op", "-")}:
            self.pos += 1
            left = PolicyNode("bin", str(tok[1]), left, self.parse_mul())
        return left

    def parse_mul(self) -> PolicyNode:
        left = self.parse_unary()
        while (tok := self._peek()) in {("op", "*"), ("op", "/"), ("op", "%")}:
            self.pos += 1
            left = PolicyNode("bin", str(tok[1]), left, self.parse_unary())
        return left

    def parse_unary(self) -> PolicyNode:
        tok = self._peek()
        if tok == ("op", "!"):
            self.pos += 1
            return PolicyNode("not", "!", self.parse_unary())
        if tok == ("op", "-"):
            self.pos += 1
            return PolicyNode("neg", "-", self.parse_unary())
        return self.parse_primary()

    def parse_primary(self) -> PolicyNode:
        tok = self._peek()
        if tok is None:
            msg = "unexpected end of policy expression"
            raise FormalDeepError(msg)
        kind, val = tok
        if kind in {"int", "bool", "str"}:
            self.pos += 1
            return PolicyNode("lit", val)
        if kind == "ident":
            self.pos += 1
            return PolicyNode("var", str(val))
        if tok == ("op", "("):
            self.pos += 1
            inner = self.parse_iff()
            if self._peek() != ("op", ")"):
                msg = "missing closing ')' in policy expression"
                raise FormalDeepError(msg)
            self.pos += 1
            return inner
        msg = f"unexpected token {val!r} in policy expression"
        raise FormalDeepError(msg)


def parse_policy_expr(expr: str) -> PolicyNode:
    tokens = _tokenize_policy(expr)
    parser = _PolicyParser(tokens)
    node = parser.parse_iff()
    if parser.pos != len(tokens):
        msg = f"trailing tokens in policy expression '{expr}'"
        raise FormalDeepError(msg)
    return node


def _pol_bool(val: formal.ExprValue) -> bool:
    if not isinstance(val, bool):
        msg = f"expected boolean, got {val!r}"
        raise FormalDeepError(msg)
    return val


def _pol_int(val: formal.ExprValue) -> int:
    if isinstance(val, bool) or not isinstance(val, int):
        msg = f"expected integer, got {val!r}"
        raise FormalDeepError(msg)
    return val


def _eval_policy_int_op(op: str, a: int, b: int) -> formal.ExprValue:
    if op in {"<", "<=", ">", ">="}:
        return {"<": a < b, "<=": a <= b, ">": a > b, ">=": a >= b}[op]
    if op in {"+", "-", "*"}:
        return {"+": a + b, "-": a - b, "*": a * b}[op]
    if b == 0:
        msg = "division or modulo by zero"
        raise FormalDeepError(msg)
    return a // b if op == "/" else a % b


def _eval_policy_bin(op: str, lv: formal.ExprValue, rv: formal.ExprValue) -> formal.ExprValue:
    if op in {"<=>", "=>", "||", "&&"}:
        lb, rb = _pol_bool(lv), _pol_bool(rv)
        return {"<=>": lb == rb, "=>": (not lb) or rb, "||": lb or rb, "&&": lb and rb}[op]
    if op in {"==", "!="}:
        eq = lv == rv and type(lv) is type(rv)
        return eq if op == "==" else not eq
    return _eval_policy_int_op(op, _pol_int(lv), _pol_int(rv))


def eval_policy_expr(node: PolicyNode, env: Mapping[str, formal.ExprValue]) -> formal.ExprValue:
    if node.kind == "lit":
        return cast("formal.ExprValue", node.value)
    if node.kind == "var":
        name = str(node.value)
        if name not in env:
            msg = f"unknown policy attribute '{name}'"
            raise FormalDeepError(msg)
        return env[name]
    if node.kind == "not":
        return not _pol_bool(eval_policy_expr(cast("PolicyNode", node.left), env))
    if node.kind == "neg":
        return -_pol_int(eval_policy_expr(cast("PolicyNode", node.left), env))
    lv = eval_policy_expr(cast("PolicyNode", node.left), env)
    rv = eval_policy_expr(cast("PolicyNode", node.right), env)
    return _eval_policy_bin(str(node.value), lv, rv)


def _parse_effect(raw: object, ctx: str) -> bool:
    cleaned = str(raw).strip().lower()
    if cleaned == "allow":
        return True
    if cleaned == "deny":
        return False
    msg = f"{ctx}: expected 'allow' or 'deny', got '{raw}'"
    raise FormalDeepError(msg)


def parse_policy_spec(text: str) -> dict[str, object]:
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        msg = f"invalid policy spec: {exc}"
        raise FormalDeepError(msg) from exc
    default_allow = _parse_effect(parsed.get("default", "deny"), "default")
    raw_domains = parsed.get("domains")
    if not isinstance(raw_domains, dict) or not raw_domains:
        msg = "policy missing non-empty [domains] table"
        raise FormalDeepError(msg)
    domains: dict[str, list[formal.ExprValue]] = {}
    for key, vals in sorted(raw_domains.items()):
        if not isinstance(vals, list) or not vals:
            msg = f"domain '{key}' must be a non-empty list"
            raise FormalDeepError(msg)
        cleaned_vals: list[formal.ExprValue] = []
        for item in vals:
            if not isinstance(item, int | bool | str):
                msg = f"domain '{key}' values must be bool, int, or str"
                raise FormalDeepError(msg)
            cleaned_vals.append(item)
        domains[str(key)] = cleaned_vals
    rules = _parse_policy_rules(parsed.get("rule", []))
    properties = _parse_policy_properties(parsed.get("property", []))
    return {
        "default_allow": default_allow,
        "domains": domains,
        "rules": rules,
        "properties": properties,
    }


def _parse_policy_rules(raw: object) -> list[dict[str, object]]:
    if not isinstance(raw, list):
        msg = "[[rule]] must be a list of tables"
        raise FormalDeepError(msg)
    rules: list[dict[str, object]] = []
    for idx, item in enumerate(raw):
        if not isinstance(item, dict):
            msg = "[[rule]] entry must be a table"
            raise FormalDeepError(msg)
        name = str(item.get("name", f"rule_{idx}"))
        allow = _parse_effect(item.get("effect", "allow"), name)
        when_raw = str(item.get("when", "")).strip()
        if not when_raw:
            msg = f"rule '{name}' missing 'when' predicate"
            raise FormalDeepError(msg)
        rules.append(
            {
                "name": name,
                "allow": allow,
                "when_raw": when_raw,
                "when": parse_policy_expr(when_raw),
            }
        )
    return rules


def _parse_policy_properties(raw: object) -> list[dict[str, object]]:
    if not isinstance(raw, list):
        msg = "[[property]] must be a list of tables"
        raise FormalDeepError(msg)
    props: list[dict[str, object]] = []
    for item in raw:
        if not isinstance(item, dict):
            msg = "[[property]] entry must be a table"
            raise FormalDeepError(msg)
        name = str(item.get("name", "property"))
        expr_raw = str(item.get("expr", "")).strip()
        if not expr_raw:
            msg = f"property '{name}' missing 'expr'"
            raise FormalDeepError(msg)
        props.append({"name": name, "expr_raw": expr_raw, "expr": parse_policy_expr(expr_raw)})
    return props


def _smt_ident(raw: str) -> str:
    return re.sub(r"[^A-Za-z0-9_]", "_", raw)


def _smt_enum(raw: str) -> str:
    return f"str_{_smt_ident(raw)}"


def _lit_to_smt(val: object) -> str:
    if isinstance(val, bool):
        return "true" if val else "false"
    if isinstance(val, int):
        return f"(- {abs(val)})" if val < 0 else str(val)
    return _smt_enum(str(val))


def _expr_to_smt(node: PolicyNode) -> str:
    if node.kind == "lit":
        return _lit_to_smt(node.value)
    if node.kind == "var":
        return _smt_ident(str(node.value))
    if node.kind == "not":
        return f"(not {_expr_to_smt(cast('PolicyNode', node.left))})"
    if node.kind == "neg":
        return f"(- {_expr_to_smt(cast('PolicyNode', node.left))})"
    op_map = {
        "<=>": "=",
        "=>": "=>",
        "||": "or",
        "&&": "and",
        "==": "=",
        "!=": "distinct",
        "<": "<",
        "<=": "<=",
        ">": ">",
        ">=": ">=",
        "+": "+",
        "-": "-",
        "*": "*",
        "/": "div",
        "%": "mod",
    }
    sym = op_map[str(node.value)]
    lhs = _expr_to_smt(cast("PolicyNode", node.left))
    rhs = _expr_to_smt(cast("PolicyNode", node.right))
    return f"({sym} {lhs} {rhs})"


def _collect_str_lits(node: PolicyNode, out: list[str]) -> None:
    if node.kind == "lit" and isinstance(node.value, str):
        if node.value not in out:
            out.append(node.value)
        return
    if node.left is not None:
        _collect_str_lits(node.left, out)
    if node.right is not None:
        _collect_str_lits(node.right, out)


def _smt_policy_ite(spec: Mapping[str, object]) -> str:
    acc = "true" if spec["default_allow"] else "false"
    for rule in reversed(cast("list[dict[str, object]]", spec["rules"])):
        cond = _expr_to_smt(cast("PolicyNode", rule["when"]))
        branch = "true" if rule["allow"] else "false"
        acc = f"(ite {cond} {branch} {acc})"
    return acc


def _collect_smt_enums(
    spec: Mapping[str, object], compare: Mapping[str, object] | None
) -> list[str]:
    domains = cast("dict[str, list[formal.ExprValue]]", spec["domains"])
    enums: list[str] = []
    for vals in domains.values():
        for v in vals:
            if isinstance(v, str) and v not in enums:
                enums.append(v)
    for rule in cast("list[dict[str, object]]", spec["rules"]):
        _collect_str_lits(cast("PolicyNode", rule["when"]), enums)
    for prop in cast("list[dict[str, object]]", spec["properties"]):
        _collect_str_lits(cast("PolicyNode", prop["expr"]), enums)
    if compare is not None:
        for rule in cast("list[dict[str, object]]", compare["rules"]):
            _collect_str_lits(cast("PolicyNode", rule["when"]), enums)
    return enums


def _smt_domain_decls(domains: Mapping[str, list[formal.ExprValue]]) -> list[str]:
    lines: list[str] = []
    for name, vals in sorted(domains.items()):
        ident = _smt_ident(name)
        first = vals[0]
        if isinstance(first, bool):
            lines.append(f"(declare-const {ident} Bool)")
        elif isinstance(first, int):
            lines.append(f"(declare-const {ident} Int)")
            disj = " ".join(f"(= {ident} {_lit_to_smt(v)})" for v in vals)
            lines.append(f"(assert (or {disj}))")
        else:
            lines.append(f"(declare-const {ident} EnumVal)")
            disj = " ".join(f"(= {ident} {_smt_enum(str(v))})" for v in vals)
            lines.append(f"(assert (or {disj}))")
    return lines


def render_smt_lib2(spec: Mapping[str, object], compare: Mapping[str, object] | None = None) -> str:
    domains = cast("dict[str, list[formal.ExprValue]]", spec["domains"])
    has_int = any(
        isinstance(v, int) and not isinstance(v, bool) for vals in domains.values() for v in vals
    )
    enums = _collect_smt_enums(spec, compare)
    lines = [f"(set-logic {'QF_UFLIA' if has_int else 'QF_UF'})"]
    if enums:
        lines.append("(declare-sort EnumVal 0)")
        lines.extend(f"(declare-const {_smt_enum(v)} EnumVal)" for v in enums)
        if len(enums) > 1:
            lines.append(f"(assert (distinct {' '.join(_smt_enum(v) for v in enums)}))")
    lines.extend(_smt_domain_decls(domains))
    lines.extend(
        [
            "(declare-const allow Bool)",
            "(declare-const deny Bool)",
            f"(assert (= allow {_smt_policy_ite(spec)}))",
            "(assert (= deny (not allow)))",
        ]
    )
    obligations = [
        _expr_to_smt(cast("PolicyNode", p["expr"]))
        for p in cast("list[dict[str, object]]", spec["properties"])
    ]
    if compare is not None:
        lines.append("(declare-const old_allow Bool)")
        lines.append(f"(assert (= old_allow {_smt_policy_ite(compare)}))")
        obligations.append("(= old_allow allow)")
    if len(obligations) == 1:
        lines.append(f"(assert (not {obligations[0]}))")
    elif obligations:
        lines.append(f"(assert (not (and {' '.join(obligations)})))")
    lines.extend(["(check-sat)", "(get-model)"])
    return "\n".join(lines) + "\n"


def _eval_policy_decision(spec: Mapping[str, object], env: Mapping[str, formal.ExprValue]) -> bool:
    for rule in cast("list[dict[str, object]]", spec["rules"]):
        if _pol_bool(eval_policy_expr(cast("PolicyNode", rule["when"]), env)):
            return bool(rule["allow"])
    return bool(spec["default_allow"])


def _run_external_solver(
    solver_cmd: str, smt_lib2: str, smt_out: Path | None
) -> tuple[str, dict[str, object] | None]:
    temp_path: Path | None = None
    if smt_out is None:
        fd, raw_path = tempfile.mkstemp(prefix="ratchet-policy-", suffix=".smt2")
        os.close(fd)
        temp_path = Path(raw_path)
        temp_path.write_text(smt_lib2, encoding="utf-8")
        target = temp_path
    else:
        target = smt_out
    cmd = (
        solver_cmd.replace("{smt}", str(target))
        if "{smt}" in solver_cmd
        else f"{solver_cmd} '{target}'"
    )
    try:
        proc = subprocess.run(cmd, shell=True, capture_output=True, text=True, check=False)  # noqa: S602 # -- configured solver command
    finally:
        if temp_path is not None:
            temp_path.unlink(missing_ok=True)
    out = proc.stdout.strip()
    has_sat = any(line.strip() == "sat" for line in out.splitlines())
    if proc.returncode != 0 or has_sat:
        return out, {
            "property": "external_smt_solver",
            "assignment": {},
            "decision": "SAT" if has_sat else "ERROR",
            "detail": (
                f"external solver failed or found counterexample (exit={proc.returncode}): {out}"
            ),
        }
    return out, None


def _check_policy_combo(
    spec: Mapping[str, object],
    *,
    compare: Mapping[str, object] | None,
    combo: Mapping[str, formal.ExprValue],
    seen: set[str],
    violations: list[dict[str, object]],
) -> None:
    properties = cast("list[dict[str, object]]", spec["properties"])
    allow = _eval_policy_decision(spec, combo)
    decision = "ALLOW" if allow else "DENY"
    prop_env: dict[str, formal.ExprValue] = {**combo, "allow": allow, "deny": not allow}
    for prop in properties:
        pname = str(prop["name"])
        if pname in seen:
            continue
        if not _pol_bool(eval_policy_expr(cast("PolicyNode", prop["expr"]), prop_env)):
            seen.add(pname)
            assignment = _state_str_map(combo)
            violations.append(
                {
                    "property": pname,
                    "assignment": assignment,
                    "decision": decision,
                    "detail": (
                        f"policy-escalation-gap: {_format_state_label(assignment)} ->"
                        f" {decision} violates '{prop['expr_raw']}'"
                    ),
                }
            )
    if compare is not None and "refactor_equivalence" not in seen:
        old_allow = _eval_policy_decision(compare, combo)
        if old_allow != allow:
            seen.add("refactor_equivalence")
            assignment = _state_str_map(combo)
            old_dec = "ALLOW" if old_allow else "DENY"
            violations.append(
                {
                    "property": "refactor_equivalence",
                    "assignment": assignment,
                    "decision": decision,
                    "detail": (
                        f"policy drift: {_format_state_label(assignment)} changed from"
                        f" {old_dec} to {decision}"
                    ),
                }
            )


def verify_policy(
    spec: Mapping[str, object],
    *,
    compare: Mapping[str, object] | None = None,
    solver_cmd: str | None = None,
    smt_out: Path | None = None,
) -> dict[str, object]:
    properties = cast("list[dict[str, object]]", spec["properties"])
    domains = cast("dict[str, list[formal.ExprValue]]", spec["domains"])
    if not properties and compare is None:
        msg = "policy must declare at least one [[property]] or provide --compare"
        raise FormalDeepError(msg)
    if compare is not None:
        old_doms = cast("dict[str, list[formal.ExprValue]]", compare["domains"])
        if sorted(old_doms) != sorted(domains):
            msg = "compared policies must declare identical [domains] attributes"
            raise FormalDeepError(msg)
    smt_lib2 = render_smt_lib2(spec, compare)
    if smt_out is not None:
        smt_out.parent.mkdir(parents=True, exist_ok=True)
        smt_out.write_text(smt_lib2, encoding="utf-8")
    keys = sorted(domains)
    combos = [
        dict(zip(keys, values, strict=True))
        for values in itertools.product(*(domains[k] for k in keys))
    ]
    violations: list[dict[str, object]] = []
    seen: set[str] = set()
    for combo in combos:
        _check_policy_combo(spec, compare=compare, combo=combo, seen=seen, violations=violations)
    solver_output: str | None = None
    if solver_cmd is not None and solver_cmd.strip():
        solver_output, solver_viol = _run_external_solver(solver_cmd, smt_lib2, smt_out)
        if solver_viol is not None:
            violations.append(solver_viol)
    passed = not violations
    total_checks = len(properties) + (1 if compare is not None else 0)
    detail = (
        f"all {total_checks} property check(s) proved across all {len(combos)} domain combinations"
        if passed
        else str(violations[0]["detail"])
    )
    return {
        "passed": passed,
        "combinations_checked": len(combos),
        "properties_checked": len(properties),
        "equivalence_checked": compare is not None,
        "violations": violations,
        "smt_lib2": smt_lib2,
        "solver_output": solver_output,
        "detail": detail,
    }


def format_policy_text(report: Mapping[str, object]) -> str:
    violations = cast("list[dict[str, object]]", report["violations"])
    status = "pass" if report["passed"] else "fail"
    lines = [
        (
            f"ratchet formal policy: {status} (combinations={report['combinations_checked']},"
            f" properties={report['properties_checked']}, violations={len(violations)})"
        ),
        f"  detail: {report['detail']}",
    ]
    for viol in violations:
        assign = _format_state_label(cast("dict[str, str]", viol["assignment"]))
        lines.append(
            f"  [FAIL] {viol['property']}: {assign} -> {viol['decision']} ({viol['detail']})"
        )
    return "\n".join(lines) + "\n"


def _simulate_model(
    spec: Mapping[str, object], actions: Sequence[str]
) -> list[dict[str, formal.ExprValue]] | None:
    cur = dict(cast("dict[str, formal.ExprValue]", spec["init"]))
    states = [dict(cur)]
    spec_actions = cast("list[dict[str, object]]", spec["actions"])
    for act_name in actions:
        applied: dict[str, formal.ExprValue] | None = None
        for act in spec_actions:
            if act["name"] != act_name:
                continue
            if formal.eval_expr(str(act["guard"]), cur) is True:
                applied = _apply_action(act, cur)
                break
        if applied is None:
            return None
        cur = applied
        states.append(dict(cur))
    return states


def _corrupt_state(state: dict[str, formal.ExprValue]) -> None:
    if not state:
        return
    key = min(state)
    val = state[key]
    if isinstance(val, bool):
        state[key] = not val
    elif isinstance(val, int):
        state[key] = val + 99
    else:
        state[key] = f"{val}_drift"


def _run_impl_oracle(
    spec: Mapping[str, object],
    actions: Sequence[str],
    model_states: Sequence[dict[str, formal.ExprValue]],
    *,
    impl_cmd: str | None,
    inject_drift: str | None,
) -> list[dict[str, formal.ExprValue]]:
    if impl_cmd is None or not impl_cmd.strip():
        observed = [dict(st) for st in model_states]
        if inject_drift is not None:
            for idx, act_name in enumerate(actions):
                if inject_drift in {"any", act_name}:
                    _corrupt_state(observed[idx + 1])
                    break
        return observed
    fd, raw_path = tempfile.mkstemp(prefix="ratchet-refine-", suffix=".json")
    os.close(fd)
    input_path = Path(raw_path)
    input_path.write_text(json.dumps({"actions": list(actions)}), encoding="utf-8")
    cmd = (
        impl_cmd.replace("{input}", str(input_path))
        if "{input}" in impl_cmd
        else f"{impl_cmd} '{input_path}'"
    )
    try:
        proc = subprocess.run(cmd, shell=True, capture_output=True, text=True, check=False)  # noqa: S602 # -- configured oracle command
    finally:
        input_path.unlink(missing_ok=True)
    if proc.returncode != 0:
        msg = f"implementation oracle exited {proc.returncode}: {proc.stderr.strip()}"
        raise FormalDeepError(msg)
    try:
        parsed = json.loads(proc.stdout.strip())
    except ValueError as exc:
        msg = f"implementation oracle emitted invalid JSON: {exc}"
        raise FormalDeepError(msg) from exc
    raw_states = parsed.get("states") if isinstance(parsed, dict) else parsed
    if not isinstance(raw_states, list):
        msg = "implementation oracle JSON must be a list or object with 'states'"
        raise FormalDeepError(msg)
    init = cast("dict[str, formal.ExprValue]", spec["init"])
    out: list[dict[str, formal.ExprValue]] = []
    for idx, item in enumerate(raw_states):
        if not isinstance(item, dict):
            msg = f"oracle state {idx} must be a JSON object"
            raise FormalDeepError(msg)
        out.append({str(k): _coerce_json_value(v, init.get(str(k))) for k, v in item.items()})
    return out


def _check_refinement_sequence(
    spec: Mapping[str, object],
    actions: Sequence[str],
    *,
    impl_cmd: str | None,
    inject_drift: str | None,
) -> tuple[int, list[dict[str, formal.ExprValue]], list[dict[str, formal.ExprValue]]] | None:
    model_states = _simulate_model(spec, actions)
    if model_states is None:
        return None
    observed = _run_impl_oracle(
        spec, actions, model_states, impl_cmd=impl_cmd, inject_drift=inject_drift
    )
    if len(observed) < len(model_states):
        return len(observed), model_states, observed
    init = cast("dict[str, formal.ExprValue]", spec["init"])
    for idx, expected in enumerate(model_states):
        if not _states_equal(expected, observed[idx], init):
            return idx, model_states, observed
    return None


def _shrink_counterexample(
    spec: Mapping[str, object],
    initial_actions: Sequence[str],
    initial_div: tuple[int, list[dict[str, formal.ExprValue]], list[dict[str, formal.ExprValue]]],
    *,
    impl_cmd: str | None,
    inject_drift: str | None,
) -> tuple[
    list[str], tuple[int, list[dict[str, formal.ExprValue]], list[dict[str, formal.ExprValue]]]
]:
    best_actions = list(initial_actions[: initial_div[0]])
    best_div = initial_div
    improved = True
    while improved and len(best_actions) > 1:
        improved = False
        chunk = max(len(best_actions) // 2, 1)
        while True:
            found_smaller = False
            for start in range(0, len(best_actions), chunk):
                candidate = best_actions[:start] + best_actions[start + chunk :]
                div = _check_refinement_sequence(
                    spec, candidate, impl_cmd=impl_cmd, inject_drift=inject_drift
                )
                if div is not None:
                    best_actions = candidate[: div[0]]
                    best_div = div
                    improved = True
                    found_smaller = True
                    break
            if found_smaller or chunk == 1:
                break
            chunk //= 2
    return best_actions, best_div


def render_refine_stub(model_name: str, *, seed: int, actions: Sequence[str], div_step: int) -> str:
    slug = re.sub(r"[^a-z0-9]+", "_", model_name.lower()).strip("_") or "model"
    lines = [
        f"def test_refine_counterexample_{slug}() -> None:",
        f"    seed = {seed}",
        "    actions = [",
        *(f'        "{act}",' for act in actions),
        "    ]",
        f"    assert seed >= 0 and len(actions) == {len(actions)}",
        f'    raise AssertionError("refinement divergence at step {div_step} for SEED={seed}")',
    ]
    return "\n".join(lines) + "\n"


def run_refinement(  # noqa: PLR0913 # -- public CLI-matching refinement options
    spec: Mapping[str, object],
    *,
    model_name: str = "model",
    seeds: int = 16,
    exact_seed: int | None = None,
    steps: int = 20,
    impl_cmd: str | None = None,
    inject_drift: str | None = None,
) -> dict[str, object]:
    if exact_seed is None and seeds < 1:
        msg = "--seeds must be at least 1"
        raise FormalDeepError(msg)
    seed_list = [exact_seed] if exact_seed is not None else list(range(1, seeds + 1))
    spec_actions = cast("list[dict[str, object]]", spec["actions"])
    seeds_run = 0
    for seed in seed_list:
        seeds_run += 1
        rng = dst.SeededRng(seed)
        state = dict(cast("dict[str, formal.ExprValue]", spec["init"]))
        actions: list[str] = []
        for _ in range(steps):
            enabled = [
                act for act in spec_actions if formal.eval_expr(str(act["guard"]), state) is True
            ]
            if not enabled:
                break
            chosen = enabled[rng.next_range(len(enabled))]
            state = _apply_action(chosen, state)
            actions.append(str(chosen["name"]))
        div = _check_refinement_sequence(
            spec, actions, impl_cmd=impl_cmd, inject_drift=inject_drift
        )
        if div is not None:
            min_actions, (div_step, model_states, observed_states) = _shrink_counterexample(
                spec, actions, div, impl_cmd=impl_cmd, inject_drift=inject_drift
            )
            limit = min(div_step, len(observed_states) - 1)
            trace_steps: list[dict[str, object]] = [
                {
                    "step": idx,
                    "action": "Init" if idx == 0 else min_actions[idx - 1],
                    "state": _state_str_map(observed_states[idx]),
                }
                for idx in range(limit + 1)
            ]
            expected_map = (
                _state_str_map(model_states[div_step]) if div_step < len(model_states) else None
            )
            observed_map = (
                _state_str_map(observed_states[div_step])
                if div_step < len(observed_states)
                else None
            )
            return {
                "passed": False,
                "seeds_run": seeds_run,
                "failing_seed": seed,
                "original_steps": len(actions),
                "minimal_actions": min_actions,
                "divergence_step": div_step,
                "expected_state": expected_map,
                "observed_state": observed_map,
                "detail": f"implementation diverged from model at step {div_step} (SEED={seed})",
                "mermaid": render_drift_mermaid(trace_steps, badge="DRIFT: refinement_divergence"),
                "regression_test": render_refine_stub(
                    model_name, seed=seed, actions=min_actions, div_step=div_step
                ),
            }
    return {
        "passed": True,
        "seeds_run": seeds_run,
        "failing_seed": None,
        "original_steps": steps,
        "minimal_actions": [],
        "divergence_step": None,
        "expected_state": None,
        "observed_state": None,
        "detail": (
            f"implementation refined reference model across {seeds_run} seed(s) x {steps} step(s)"
        ),
        "mermaid": "",
        "regression_test": "",
    }


def format_refine_text(report: Mapping[str, object]) -> str:
    status = "pass" if report["passed"] else "fail"
    lines = [
        f"ratchet formal refine: {status} (seeds={report['seeds_run']})",
        f"  detail: {report['detail']}",
    ]
    if report["failing_seed"] is not None:
        acts = ", ".join(cast("list[str]", report["minimal_actions"]))
        lines.append(
            f"  SEED={report['failing_seed']} minimal_actions=[{acts}]"
            f" (shrunk from {report['original_steps']} steps)"
        )
    if isinstance(report.get("expected_state"), dict):
        lines.append(
            f"  expected: {_format_state_label(cast('dict[str, str]', report['expected_state']))}"
        )
    if isinstance(report.get("observed_state"), dict):
        lines.append(
            f"  observed: {_format_state_label(cast('dict[str, str]', report['observed_state']))}"
        )
    if not report["passed"]:
        lines.append(f"```mermaid\n{report['mermaid']}```")
    return "\n".join(lines) + "\n"


def _parse_exact_int(raw: object, field: str) -> tuple[int | None, str | None]:
    if isinstance(raw, float):
        return None, f"floating-point value {raw} forbidden in exact-quantity field '{field}'"
    if isinstance(raw, bool):
        msg = f"field '{field}' must be an exact integer"
        raise FormalDeepError(msg)
    if isinstance(raw, int):
        return raw, None
    if isinstance(raw, str):
        try:
            return int(raw.strip()), None
        except ValueError as exc:
            msg = f"invalid integer in '{field}'"
            raise FormalDeepError(msg) from exc
    msg = f"field '{field}' must be an exact integer"
    raise FormalDeepError(msg)


def _parse_rational(raw: object) -> tuple[Fraction | None, str | None]:
    if isinstance(raw, float):
        return None, f"floating-point value {raw} forbidden in expected_exact"
    if isinstance(raw, bool):
        return None, None
    if isinstance(raw, int):
        return Fraction(raw, 1), None
    if isinstance(raw, str):
        try:
            return Fraction(raw.strip()), None
        except (ValueError, ZeroDivisionError) as exc:
            msg = f"invalid exact rational '{raw}'"
            raise FormalDeepError(msg) from exc
    return None, None


def _fmt_fraction(val: Fraction) -> str:
    return str(val.numerator) if val.denominator == 1 else f"{val.numerator}/{val.denominator}"


def _parse_tx_dict(item: Mapping[str, object], idx: int) -> dict[str, object]:
    tx_id = str(item.get("id", f"tx-{idx}"))
    kind = str(item.get("kind", "transfer"))
    scope = str(item.get("account", "_ledger"))
    raw_nonce = item.get("nonce")
    nonce = (
        raw_nonce
        if isinstance(raw_nonce, int) and not isinstance(raw_nonce, bool) and raw_nonce >= 0
        else None
    )
    exp_rat: Fraction | None = None
    if "expected_exact" in item:
        exp_rat, float_err = _parse_rational(item["expected_exact"])
        if float_err is not None:
            return {
                "id": tx_id,
                "kind": kind,
                "scope": scope,
                "nonce": nonce,
                "float_error": float_err,
                "entries": [],
            }
    booked: int | None = None
    if "booked_minor_units" in item:
        booked, float_err = _parse_exact_int(item["booked_minor_units"], "booked_minor_units")
        if float_err is not None:
            return {
                "id": tx_id,
                "kind": kind,
                "scope": scope,
                "nonce": nonce,
                "float_error": float_err,
                "entries": [],
            }
    raw_entries = item.get("entries")
    if not isinstance(raw_entries, list):
        msg = f"tx '{tx_id}' missing 'entries' list"
        raise FormalDeepError(msg)
    entries: list[tuple[str, int]] = []
    for entry in raw_entries:
        if (
            not isinstance(entry, dict)
            or not isinstance(entry.get("account"), str)
            or "delta" not in entry
        ):
            msg = f"tx '{tx_id}' entry must declare string 'account' and integer 'delta'"
            raise FormalDeepError(msg)
        delta, float_err = _parse_exact_int(entry["delta"], "delta")
        if float_err is not None:
            return {
                "id": tx_id,
                "kind": kind,
                "scope": scope,
                "nonce": nonce,
                "float_error": float_err,
                "entries": [],
            }
        entries.append((str(entry["account"]), cast("int", delta)))
    return {
        "id": tx_id,
        "kind": kind,
        "scope": scope,
        "nonce": nonce,
        "expected_exact": exp_rat,
        "booked_minor_units": booked,
        "entries": entries,
        "float_error": None,
    }


def _parse_jsonl_ledger(
    text: str,
    accounts: dict[str, dict[str, object]],
    *,
    allow_mint_burn: bool,
) -> tuple[bool, list[dict[str, object]]]:
    txs: list[dict[str, object]] = []
    for line_no, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except ValueError as exc:
            msg = f"line {line_no}: {exc}"
            raise FormalDeepError(msg) from exc
        if not isinstance(obj, dict):
            msg = f"line {line_no}: ledger entry must be a JSON object"
            raise FormalDeepError(msg)
        if obj.get("type") == "init":
            if isinstance(obj.get("allow_mint_burn"), bool):
                allow_mint_burn = bool(obj["allow_mint_burn"])
            raw_accts = obj.get("accounts")
            if isinstance(raw_accts, dict):
                _load_accounts_map(raw_accts, accounts)
            continue
        txs.append(_parse_tx_dict(obj, len(txs)))
    return allow_mint_burn, txs


def _load_accounts_map(
    raw_accts: Mapping[str, object], accounts: dict[str, dict[str, object]]
) -> None:
    for name, spec in raw_accts.items():
        if isinstance(spec, dict):
            if "balance" not in spec:
                msg = f"account '{name}' missing 'balance'"
                raise FormalDeepError(msg)
            bal, float_err = _parse_exact_int(spec["balance"], str(name))
            if float_err is not None:
                raise FormalDeepError(float_err)
            non_neg = bool(spec.get("non_negative", True))
            raw_nonce = spec.get("nonce")
            last_nonce = (
                raw_nonce
                if isinstance(raw_nonce, int) and not isinstance(raw_nonce, bool) and raw_nonce >= 0
                else None
            )
            accounts[str(name)] = {
                "balance": cast("int", bal),
                "non_negative": non_neg,
                "last_nonce": last_nonce,
            }
        else:
            bal, float_err = _parse_exact_int(spec, str(name))
            if float_err is not None:
                raise FormalDeepError(float_err)
            accounts[str(name)] = {
                "balance": cast("int", bal),
                "non_negative": True,
                "last_nonce": None,
            }


def _conservation_fail(  # noqa: PLR0913 # -- structured conservation failure payload
    *,
    checked: int,
    supply: int,
    kind: str,
    tx_id: str,
    expected: str,
    actual: str,
    drift: str,
    detail: str,
) -> dict[str, object]:
    return {
        "passed": False,
        "transactions_checked": checked,
        "total_supply": str(supply),
        "violation_kind": kind,
        "tx_id": tx_id,
        "expected": expected,
        "actual": actual,
        "drift": drift,
        "detail": detail,
    }


def _check_tx_precision_and_nonce(
    tx: Mapping[str, object],
    nonces: dict[str, int],
    *,
    checked: int,
    supply_before: int,
) -> dict[str, object] | None:
    tx_id = str(tx["id"])
    if tx.get("float_error") is not None:
        return _conservation_fail(
            checked=checked,
            supply=supply_before,
            kind="conservation-leak",
            tx_id=tx_id,
            expected="exact integer",
            actual="float",
            drift="precision-loss",
            detail=f"tx '{tx_id}': {tx['float_error']}",
        )
    entries = cast("list[tuple[str, int]]", tx["entries"])
    if isinstance(tx.get("expected_exact"), Fraction):
        exp = cast("Fraction", tx["expected_exact"])
        booked_raw = tx.get("booked_minor_units")
        booked = (
            booked_raw
            if isinstance(booked_raw, int)
            else sum(delta for _, delta in entries if delta > 0)
        )
        if exp != Fraction(booked, 1):
            drift = exp - Fraction(booked, 1)
            return _conservation_fail(
                checked=checked,
                supply=supply_before,
                kind="conservation-leak",
                tx_id=tx_id,
                expected=_fmt_fraction(exp),
                actual=str(booked),
                drift=_fmt_fraction(drift),
                detail=(
                    f"tx '{tx_id}' conservation-leak: expected={_fmt_fraction(exp)}"
                    f" actual={booked} drift={_fmt_fraction(drift)}"
                ),
            )
    if tx.get("nonce") is not None:
        nonce = cast("int", tx["nonce"])
        scope = str(tx["scope"])
        expected_nonce = nonces.get(scope, 0) + 1
        if nonce != expected_nonce:
            drift_i = nonce - expected_nonce
            return _conservation_fail(
                checked=checked,
                supply=supply_before,
                kind="nonce_violation",
                tx_id=tx_id,
                expected=str(expected_nonce),
                actual=str(nonce),
                drift=str(drift_i),
                detail=(
                    f"tx '{tx_id}' nonce violation for '{scope}': expected={expected_nonce}"
                    f" actual={nonce} drift={drift_i}"
                ),
            )
        nonces[scope] = nonce
    return None


def _verify_single_tx(
    accounts: dict[str, dict[str, object]],
    nonces: dict[str, int],
    *,
    allow_mint_burn: bool,
    checked: int,
    tx: Mapping[str, object],
) -> dict[str, object] | None:
    supply_before = sum(cast("int", a["balance"]) for a in accounts.values())
    if (
        early := _check_tx_precision_and_nonce(
            tx, nonces, checked=checked, supply_before=supply_before
        )
    ) is not None:
        return early
    tx_id = str(tx["id"])
    entries = cast("list[tuple[str, int]]", tx["entries"])
    debits = sum(-delta for _, delta in entries if delta < 0)
    credit_sum = sum(delta for _, delta in entries if delta > 0)
    kind = str(tx["kind"])
    is_supply_op = kind in {"mint", "burn"}
    if is_supply_op and not allow_mint_burn:
        return _conservation_fail(
            checked=checked,
            supply=supply_before,
            kind="unauthorized_supply_change",
            tx_id=tx_id,
            expected="transfer",
            actual=kind,
            drift=str(credit_sum - debits),
            detail=f"tx '{tx_id}' attempted '{kind}' while allow_mint_burn is false",
        )
    if not is_supply_op and debits != credit_sum:
        drift_i = credit_sum - debits
        return _conservation_fail(
            checked=checked,
            supply=supply_before,
            kind="double_entry_imbalance",
            tx_id=tx_id,
            expected=str(debits),
            actual=str(credit_sum),
            drift=str(drift_i),
            detail=(
                f"tx '{tx_id}' double-entry imbalance: expected={debits}"
                f" actual={credit_sum} drift={drift_i}"
            ),
        )
    for account_name, delta in entries:
        acct = accounts.setdefault(
            account_name, {"balance": 0, "non_negative": True, "last_nonce": None}
        )
        acct["balance"] = cast("int", acct["balance"]) + delta
    for name, acct in sorted(accounts.items()):
        bal = cast("int", acct["balance"])
        if acct["non_negative"] and bal < 0:
            return _conservation_fail(
                checked=checked,
                supply=sum(cast("int", a["balance"]) for a in accounts.values()),
                kind="negative_balance",
                tx_id=tx_id,
                expected=">= 0",
                actual=str(bal),
                drift=str(bal),
                detail=f"tx '{tx_id}' drove non-negative account '{name}' to {bal}",
            )
    return None


def check_conservation(
    spec_text: str, *, is_jsonl: bool = False, extra_tx_jsonl: str | None = None
) -> dict[str, object]:
    accounts: dict[str, dict[str, object]] = {}
    allow_mint_burn = False
    txs: list[dict[str, object]] = []
    if is_jsonl:
        allow_mint_burn, txs = _parse_jsonl_ledger(spec_text, accounts, allow_mint_burn=False)
    else:
        try:
            parsed = tomllib.loads(spec_text)
        except tomllib.TOMLDecodeError as exc:
            msg = f"invalid ledger spec: {exc}"
            raise FormalDeepError(msg) from exc
        allow_mint_burn = bool(parsed.get("allow_mint_burn", False))
        raw_accts = parsed.get("accounts")
        if isinstance(raw_accts, dict):
            _load_accounts_map(raw_accts, accounts)
        raw_txs = parsed.get("tx", [])
        if not isinstance(raw_txs, list):
            msg = "[[tx]] must be a list of tables"
            raise FormalDeepError(msg)
        for idx, item in enumerate(raw_txs):
            if not isinstance(item, dict):
                msg = "[[tx]] entry must be a table"
                raise FormalDeepError(msg)
            txs.append(_parse_tx_dict(item, idx))
    if extra_tx_jsonl is not None:
        allow_mint_burn, more = _parse_jsonl_ledger(
            extra_tx_jsonl, accounts, allow_mint_burn=allow_mint_burn
        )
        txs.extend(more)
    nonces = {
        name: acct["last_nonce"]
        for name, acct in accounts.items()
        if isinstance(acct["last_nonce"], int)
    }
    for idx, tx in enumerate(txs, start=1):
        fail = _verify_single_tx(
            accounts, nonces, allow_mint_burn=allow_mint_burn, checked=idx, tx=tx
        )
        if fail is not None:
            return fail
    final_supply = sum(cast("int", a["balance"]) for a in accounts.values())
    return {
        "passed": True,
        "transactions_checked": len(txs),
        "total_supply": str(final_supply),
        "violation_kind": None,
        "tx_id": None,
        "expected": None,
        "actual": None,
        "drift": None,
        "detail": (
            f"all {len(txs)} transaction(s) preserved double-entry, exact-arithmetic,"
            f" nonce, and supply conservation (supply={final_supply})"
        ),
    }


def format_conservation_text(report: Mapping[str, object]) -> str:
    status = "pass" if report["passed"] else "fail"
    lines = [
        (
            f"ratchet formal conservation: {status} (transactions={report['transactions_checked']},"
            f" total_supply={report['total_supply']})"
        ),
        f"  detail: {report['detail']}",
    ]
    if report["tx_id"] is not None:
        lines.append(
            f"  tx={report['tx_id']} expected={report['expected'] or ''}"
            f" actual={report['actual'] or ''} drift={report['drift'] or ''}"
        )
    return "\n".join(lines) + "\n"


def load_deep_cache(root: Path) -> dict[str, dict[str, object]]:
    path = root / DEEP_CACHE_PATH
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    checks = raw.get("checks") if isinstance(raw, dict) else None
    if not isinstance(checks, dict):
        return {}
    return {str(k): v for k, v in checks.items() if isinstance(v, dict)}


def record_deep_check(root: Path, *, engine: str, target: str, passed: bool, detail: str) -> None:
    checks = load_deep_cache(root)
    checks[f"{engine}:{target}"] = {
        "engine": engine,
        "target": target,
        "passed": passed,
        "detail": detail,
    }
    dest = root / DEEP_CACHE_PATH
    dest.parent.mkdir(parents=True, exist_ok=True)
    payload = {"version": 1, "checks": checks}
    dest.write_text(json.dumps(payload, separators=(",", ":")) + "\n", encoding="utf-8")


def _delegate_native(subcommand: str, args: Sequence[str]) -> int | None:
    native = ratchet_bin.resolve_binary(allow_download=False)
    if native is None:
        return None
    proc = subprocess.run(
        [str(native), "formal", subcommand, *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.stdout:
        sys.stdout.write(proc.stdout)
    if proc.stderr:
        sys.stderr.write(proc.stderr)
    return proc.returncode


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="formal_deep.py")
    sub = parser.add_subparsers(dest="command", required=True)

    tc = sub.add_parser("trace-check")
    tc.add_argument("--spec", type=Path, required=True)
    tc.add_argument("--trace", type=Path, required=True)
    tc.add_argument("--out-mermaid", type=Path, default=None)
    tc.add_argument("--record-root", type=Path, default=None)
    tc.add_argument("--json", action="store_true")
    tc.add_argument("--offline", action="store_true")

    pol = sub.add_parser("policy")
    pol.add_argument("--spec", type=Path, required=True)
    pol.add_argument("--compare", type=Path, default=None)
    pol.add_argument("--smt-out", type=Path, default=None)
    pol.add_argument("--solver-cmd", default=None)
    pol.add_argument("--record-root", type=Path, default=None)
    pol.add_argument("--json", action="store_true")
    pol.add_argument("--offline", action="store_true")

    ref = sub.add_parser("refine")
    ref.add_argument("--spec", type=Path, required=True)
    ref.add_argument("--impl-cmd", default=None)
    ref.add_argument("--inject-drift", default=None)
    ref.add_argument("--seeds", type=int, default=16)
    ref.add_argument("--seed", type=int, default=None)
    ref.add_argument("--steps", type=int, default=20)
    ref.add_argument("--out-test", type=Path, default=None)
    ref.add_argument("--record-root", type=Path, default=None)
    ref.add_argument("--json", action="store_true")
    ref.add_argument("--offline", action="store_true")

    cons = sub.add_parser("conservation")
    cons.add_argument("--spec", type=Path, required=True)
    cons.add_argument("--tx", type=Path, default=None)
    cons.add_argument("--record-root", type=Path, default=None)
    cons.add_argument("--json", action="store_true")
    cons.add_argument("--offline", action="store_true")
    return parser


def _emit_report(report: Mapping[str, object], text: str, *, json_mode: bool) -> int:
    if json_mode:
        public = {k: v for k, v in report.items() if k != "smt_lib2"}
        sys.stdout.write(json.dumps(public, separators=(",", ":")) + "\n")
    else:
        sys.stdout.write(text)
    return 0 if report["passed"] else 1


def _maybe_record(options: argparse.Namespace, report: Mapping[str, object]) -> None:
    if options.record_root is not None:
        record_deep_check(
            options.record_root.resolve(),
            engine=options.command,
            target=options.spec.stem,
            passed=bool(report["passed"]),
            detail=str(report["detail"]),
        )


def _run_command(options: argparse.Namespace) -> int:
    if options.command == "trace-check":
        spec = load_state_machine_spec(options.spec)
        report = check_runtime_trace(spec, options.trace.read_text(encoding="utf-8"))
        if options.out_mermaid is not None:
            options.out_mermaid.parent.mkdir(parents=True, exist_ok=True)
            options.out_mermaid.write_text(str(report["mermaid"]), encoding="utf-8")
        _maybe_record(options, report)
        return _emit_report(report, format_trace_check_text(report), json_mode=options.json)
    if options.command == "policy":
        spec = parse_policy_spec(options.spec.read_text(encoding="utf-8"))
        compare = (
            parse_policy_spec(options.compare.read_text(encoding="utf-8"))
            if options.compare is not None
            else None
        )
        report = verify_policy(
            spec, compare=compare, solver_cmd=options.solver_cmd, smt_out=options.smt_out
        )
        _maybe_record(options, report)
        return _emit_report(report, format_policy_text(report), json_mode=options.json)
    if options.command == "refine":
        spec = load_state_machine_spec(options.spec)
        report = run_refinement(
            spec,
            model_name=options.spec.stem,
            seeds=options.seeds,
            exact_seed=options.seed,
            steps=options.steps,
            impl_cmd=options.impl_cmd,
            inject_drift=options.inject_drift,
        )
        if not report["passed"] and options.out_test is not None:
            options.out_test.parent.mkdir(parents=True, exist_ok=True)
            options.out_test.write_text(str(report["regression_test"]), encoding="utf-8")
        _maybe_record(options, report)
        return _emit_report(report, format_refine_text(report), json_mode=options.json)
    spec_text = options.spec.read_text(encoding="utf-8")
    extra_tx = options.tx.read_text(encoding="utf-8") if options.tx is not None else None
    report = check_conservation(
        spec_text, is_jsonl=options.spec.suffix.lower() == ".jsonl", extra_tx_jsonl=extra_tx
    )
    _maybe_record(options, report)
    return _emit_report(report, format_conservation_text(report), json_mode=options.json)


def main(argv: Sequence[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv[1:])
    options = _build_parser().parse_args(raw)
    if not options.offline and options.record_root is None:
        native_code = _delegate_native(options.command, raw[1:])
        if native_code is not None:
            return native_code
    try:
        return _run_command(options)
    except (FormalDeepError, formal.FormalError, OSError) as exc:
        sys.stderr.write(f"formal {options.command}: {exc}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
