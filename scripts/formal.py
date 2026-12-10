#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from collections import deque
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, cast

import dst
import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

MANIFEST_PATH = Path("formal/manifest.toml")
CACHE_PATH = Path(".ratchet/formal-cache.json")
CACHE_VERSION = 1

BACKEND_ALIASES: dict[str, str] = {
    "state-machine-spec": "state-machine-spec",
    "state-machine-json": "state-machine-json",
    "theorem-proof": "theorem-proof",
    "bounded-checker": "bounded-checker",
    "stateful-model": "stateful-model",
    "deterministic-sim": "deterministic-sim",
    "tla": "state-machine-spec",
    "tla-spec": "state-machine-spec",
    "quint": "state-machine-json",
    "lean": "theorem-proof",
    "bounded": "bounded-checker",
    "stateful": "stateful-model",
    "dst": "deterministic-sim",
}

TOKEN_RE = re.compile(
    r"\s*(?:"
    r"(?P<op>\|\||\\/|&&|/\\|/=|!=|==|<=|>=|[()+\-*/%~!=<>])"
    r'|"(?P<str>[^"]*)"'
    r"|(?P<int>\d+)"
    r"|(?P<ident>[A-Za-z_][A-Za-z0-9_]*)"
    r"|(?P<bad>.)"
    r")"
)
IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
METRIC_RE = re.compile(r"\b(states|depth)=(\d+)\b")


class FormalError(ValueError):
    pass


def normalize_backend(raw: str) -> str:
    key = raw.strip().lower()
    if key not in BACKEND_ALIASES:
        msg = f"unknown formal backend '{raw}'"
        raise FormalError(msg)
    return BACKEND_ALIASES[key]


def _starter_spec(backend: str, name: str) -> tuple[str, str]:
    if backend == "theorem-proof":
        return (
            f"formal/{name}.proof",
            f"theorem {name}_preserves_bounds (n : Nat) : n <= n := by\n  exact Nat.le_refl n\n",
        )
    if backend == "deterministic-sim":
        return (
            f"formal/{name}.toml",
            'scenario = "all"\nseeds = 16\ninject_bug = false\n',
        )
    return (
        f"formal/{name}.toml",
        (
            "max_states = 2000\n\n"
            "[init]\n"
            "locked = false\n"
            "count = 0\n\n"
            "[[action]]\n"
            'name = "acquire"\n'
            'guard = "locked == false && count < 3"\n'
            'updates = ["locked = true", "count = count + 1"]\n\n'
            "[[action]]\n"
            'name = "release"\n'
            'guard = "locked == true"\n'
            'updates = ["locked = false"]\n\n'
            "[[invariant]]\n"
            'name = "bounded_count"\n'
            'expr = "count <= 3"\n'
        ),
    )


def init_formal(
    root: Path,
    *,
    backend: str = "state-machine-spec",
    name: str = "model",
    force: bool = False,
) -> dict[str, object]:
    canonical = normalize_backend(backend)
    cleaned = name.strip()
    if not cleaned:
        msg = "model name must not be empty"
        raise FormalError(msg)
    spec_rel, spec_body = _starter_spec(canonical, cleaned)
    manifest_file = root / MANIFEST_PATH
    spec_file = root / spec_rel
    if not force and manifest_file.exists():
        msg = f"{MANIFEST_PATH} already exists (use --force to overwrite)"
        raise FormalError(msg)
    if not force and spec_file.exists():
        msg = f"{spec_rel} already exists (use --force to overwrite)"
        raise FormalError(msg)
    manifest_file.parent.mkdir(parents=True, exist_ok=True)
    manifest_body = (
        "version = 1\n\n"
        "[[model]]\n"
        f'name = "{cleaned}"\n'
        f'backend = "{canonical}"\n'
        f'spec = "{spec_rel}"\n'
        "mirrors = []\n"
        'prover_version = "builtin-1"\n'
        "min_states = 1\n"
        "max_states = 2000\n"
    )
    manifest_file.write_text(manifest_body, encoding="utf-8")
    spec_file.write_text(spec_body, encoding="utf-8")
    return {
        "backend": canonical,
        "manifest_path": MANIFEST_PATH.as_posix(),
        "spec_path": spec_rel,
        "files_written": [MANIFEST_PATH.as_posix(), spec_rel],
    }


@dataclass(frozen=True)
class ModelEntry:
    name: str
    backend: str
    spec: str
    mirrors: tuple[str, ...]
    prover_cmd: str
    prover_version: str
    allowed_axioms: tuple[str, ...]
    differential_cmd: str
    max_states: int
    min_states: int
    planted_fault_spec: str


def _str_list(table: Mapping[str, object], key: str) -> tuple[str, ...]:
    raw = table.get(key)
    if raw is None:
        return ()
    if not isinstance(raw, list) or not all(isinstance(item, str) for item in raw):
        msg = f"'{key}' must be a list of strings"
        raise FormalError(msg)
    return tuple(raw)


def _opt_int(table: Mapping[str, object], key: str, default: int) -> int:
    raw = table.get(key, default)
    if isinstance(raw, bool) or not isinstance(raw, int):
        return default
    return raw


def _parse_model_entry(item: object) -> ModelEntry:
    if not isinstance(item, dict):
        msg = "[[model]] entry must be a table"
        raise FormalError(msg)
    name = item.get("name")
    if not isinstance(name, str) or not name.strip():
        msg = "[[model]] missing non-empty 'name'"
        raise FormalError(msg)
    backend = normalize_backend(str(item.get("backend", "")))
    spec = item.get("spec")
    if not isinstance(spec, str) or not spec.strip():
        msg = f"model '{name}' missing 'spec'"
        raise FormalError(msg)
    return ModelEntry(
        name=name.strip(),
        backend=backend,
        spec=spec.strip(),
        mirrors=_str_list(item, "mirrors"),
        prover_cmd=str(item.get("prover_cmd", "")),
        prover_version=str(item.get("prover_version", "builtin-1")),
        allowed_axioms=_str_list(item, "allowed_axioms"),
        differential_cmd=str(item.get("differential_cmd", "")),
        max_states=_opt_int(item, "max_states", 10_000),
        min_states=_opt_int(item, "min_states", 1),
        planted_fault_spec=str(item.get("planted_fault_spec", "")),
    )


def parse_manifest(text: str) -> list[ModelEntry]:
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        msg = f"invalid formal manifest: {exc}"
        raise FormalError(msg) from exc
    raw_models = data.get("model")
    if not isinstance(raw_models, list) or not raw_models:
        msg = "invalid formal manifest: missing [[model]] entries"
        raise FormalError(msg)
    return [_parse_model_entry(item) for item in raw_models]


def load_manifest(path: Path) -> list[ModelEntry]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        msg = f"cannot read formal manifest {path}: {exc}"
        raise FormalError(msg) from exc
    return parse_manifest(text)


ExprValue = int | bool | str


def _tokenize_expr(expr: str) -> list[tuple[str, ExprValue]]:
    tokens: list[tuple[str, ExprValue]] = []
    pos = 0
    while pos < len(expr):
        match = TOKEN_RE.match(expr, pos)
        if match is None:  # pragma: no cover # -- regex matches any character
            break
        pos = match.end()
        if match.group("bad") is not None:
            msg = f"unexpected token '{match.group('bad')}'"
            raise FormalError(msg)
        if (op := match.group("op")) is not None:
            normalized = {
                "\\/": "||",
                "/\\": "&&",
                "/=": "!=",
                "~": "!",
                "=": "==",
            }.get(op, op)
            tokens.append(("op", normalized))
        elif (sval := match.group("str")) is not None:
            tokens.append(("str", sval))
        elif (ival := match.group("int")) is not None:
            tokens.append(("int", int(ival)))
        else:
            tokens.append(_classify_word(match.group("ident")))
    if not tokens:
        msg = "empty expression"
        raise FormalError(msg)
    return tokens


def _classify_word(word: str) -> tuple[str, ExprValue]:
    if word in {"true", "TRUE"}:
        return ("bool", True)
    if word in {"false", "FALSE"}:
        return ("bool", False)
    if word == "and":
        return ("op", "&&")
    if word == "or":
        return ("op", "||")
    if word == "not":
        return ("op", "!")
    return ("ident", word)


def _as_int(val: ExprValue) -> int:
    if isinstance(val, bool) or not isinstance(val, int):
        msg = f"expected integer, got {val!r}"
        raise FormalError(msg)
    return val


def _as_bool(val: ExprValue) -> bool:
    if not isinstance(val, bool):
        msg = f"expected boolean, got {val!r}"
        raise FormalError(msg)
    return val


class _ExprParser:
    def __init__(
        self, tokens: Sequence[tuple[str, ExprValue]], env: Mapping[str, ExprValue]
    ) -> None:
        self._tokens = tokens
        self._env = env
        self.pos = 0

    def _peek(self) -> tuple[str, ExprValue] | None:
        return self._tokens[self.pos] if self.pos < len(self._tokens) else None

    def parse_or(self) -> ExprValue:
        left = self.parse_and()
        while self._peek() == ("op", "||"):
            self.pos += 1
            right = self.parse_and()
            left = _as_bool(left) or _as_bool(right)
        return left

    def parse_and(self) -> ExprValue:
        left = self.parse_cmp()
        while self._peek() == ("op", "&&"):
            self.pos += 1
            right = self.parse_cmp()
            left = _as_bool(left) and _as_bool(right)
        return left

    def parse_cmp(self) -> ExprValue:
        left = self.parse_add()
        tok = self._peek()
        if tok is None or tok[0] != "op" or tok[1] not in {"==", "!=", "<", "<=", ">", ">="}:
            return left
        self.pos += 1
        right = self.parse_add()
        op = tok[1]
        if op == "==":
            return left == right and type(left) is type(right)
        if op == "!=":
            return left != right or type(left) is not type(right)
        a, b = _as_int(left), _as_int(right)
        return {"<": a < b, "<=": a <= b, ">": a > b, ">=": a >= b}[str(op)]

    def parse_add(self) -> ExprValue:
        left = self.parse_mul()
        while (tok := self._peek()) is not None and tok in {("op", "+"), ("op", "-")}:
            self.pos += 1
            right = self.parse_mul()
            a, b = _as_int(left), _as_int(right)
            left = a + b if tok[1] == "+" else a - b
        return left

    def parse_mul(self) -> ExprValue:
        left = self.parse_unary()
        while (tok := self._peek()) is not None and tok in {("op", "*"), ("op", "/"), ("op", "%")}:
            self.pos += 1
            right = self.parse_unary()
            a, b = _as_int(left), _as_int(right)
            if tok[1] == "*":
                left = a * b
            elif b == 0:
                msg = "division or modulo by zero"
                raise FormalError(msg)
            else:
                left = a // b if tok[1] == "/" else a % b
        return left

    def parse_unary(self) -> ExprValue:
        tok = self._peek()
        if tok == ("op", "!"):
            self.pos += 1
            return not _as_bool(self.parse_unary())
        if tok == ("op", "-"):
            self.pos += 1
            return -_as_int(self.parse_unary())
        return self.parse_primary()

    def parse_primary(self) -> ExprValue:
        tok = self._peek()
        if tok is None:
            msg = "unexpected end of expression"
            raise FormalError(msg)
        kind, val = tok
        if kind in {"int", "bool", "str"}:
            self.pos += 1
            return val
        if kind == "ident":
            self.pos += 1
            name = str(val)
            if name not in self._env:
                msg = f"unknown state variable '{name}'"
                raise FormalError(msg)
            return self._env[name]
        if tok == ("op", "("):
            self.pos += 1
            inner = self.parse_or()
            if self._peek() != ("op", ")"):
                msg = "missing closing ')'"
                raise FormalError(msg)
            self.pos += 1
            return inner
        msg = f"unexpected token {val!r}"
        raise FormalError(msg)


def eval_expr(expr: str, env: Mapping[str, ExprValue]) -> ExprValue:
    tokens = _tokenize_expr(expr)
    parser = _ExprParser(tokens, env)
    result = parser.parse_or()
    if parser.pos != len(tokens):
        msg = f"trailing tokens in '{expr}'"
        raise FormalError(msg)
    return result


def _parse_update(raw: str) -> tuple[str, str]:
    if "=" not in raw:
        msg = f"update '{raw}' must be 'var = expr'"
        raise FormalError(msg)
    lhs, rhs = raw.split("=", 1)
    var = lhs.strip().rstrip("'").strip()
    expr = rhs.strip()
    if not var or not expr:
        msg = f"malformed update '{raw}'"
        raise FormalError(msg)
    return var, expr


def parse_toml_spec(text: str, default_max_states: int) -> dict[str, object]:
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        msg = f"invalid spec: {exc}"
        raise FormalError(msg) from exc
    init_raw = parsed.get("init")
    if not isinstance(init_raw, dict):
        msg = "spec missing [init] table"
        raise FormalError(msg)
    init: dict[str, ExprValue] = {}
    for key, val in init_raw.items():
        if not isinstance(val, int | bool | str):
            msg = "[init] values must be int, bool, or str"
            raise FormalError(msg)
        init[str(key)] = val
    actions = _parse_toml_actions(parsed.get("action", []))
    invariants = _parse_toml_invariants(parsed.get("invariant", []))
    return {
        "max_states": _opt_int(parsed, "max_states", default_max_states),
        "init": init,
        "actions": actions,
        "invariants": invariants,
    }


def _parse_toml_actions(raw: object) -> list[dict[str, object]]:
    if not isinstance(raw, list):
        msg = "[[action]] must be a list of tables"
        raise FormalError(msg)
    out: list[dict[str, object]] = []
    for item in raw:
        if not isinstance(item, dict):
            msg = "[[action]] entry must be a table"
            raise FormalError(msg)
        updates = [_parse_update(u) for u in _str_list(item, "updates")]
        name = str(item.get("name", "")).strip() or "step"
        guard = str(item.get("guard", "true"))
        out.append({"name": name, "guard": guard, "updates": updates})
    return out


def _parse_toml_invariants(raw: object) -> list[tuple[str, str]]:
    if not isinstance(raw, list) or not raw:
        msg = "spec must declare at least one [[invariant]]"
        raise FormalError(msg)
    out: list[tuple[str, str]] = []
    for item in raw:
        if not isinstance(item, dict):
            msg = "[[invariant]] entry must be a table"
            raise FormalError(msg)
        name = str(item.get("name", "invariant"))
        expr = str(item.get("expr", "")).strip()
        if not expr:
            msg = f"invariant '{name}' missing 'expr'"
            raise FormalError(msg)
        out.append((name, expr))
    return out


def _state_str_map(state: Mapping[str, ExprValue]) -> dict[str, str]:
    return {
        k: (str(v).lower() if isinstance(v, bool) else str(v)) for k, v in sorted(state.items())
    }


def _state_key(state: Mapping[str, ExprValue]) -> str:
    return ",".join(f"{k}={v}" for k, v in _state_str_map(state).items())


def _violated_invariant(
    invariants: Sequence[tuple[str, str]], state: Mapping[str, ExprValue]
) -> str | None:
    for name, expr in invariants:
        if not _as_bool(eval_expr(expr, state)):
            return name
    return None


def run_bfs_check(
    model_name: str, spec: Mapping[str, object], *, min_states: int = 1
) -> dict[str, object]:
    init = cast("dict[str, ExprValue]", spec["init"])
    actions = cast("list[dict[str, object]]", spec["actions"])
    invariants = cast("list[tuple[str, str]]", spec["invariants"])
    max_states = int(str(spec["max_states"]))
    init_step: dict[str, object] = {"step": 0, "action": "Init", "state": _state_str_map(init)}
    if (viol := _violated_invariant(invariants, init)) is not None:
        return _bfs_fail(
            model_name,
            viol,
            steps=[init_step],
            states_explored=1,
            detail=f"invariant '{viol}' violated in Init",
        )
    visited = {_state_key(init)}
    queue: deque[tuple[dict[str, ExprValue], list[dict[str, object]]]] = deque(
        [(init, [init_step])]
    )
    max_depth = 0
    while queue:
        state, path = queue.popleft()
        max_depth = max(max_depth, len(path) - 1)
        fail = _expand_bfs_node(
            model_name=model_name,
            state=state,
            path=path,
            actions=actions,
            invariants=invariants,
            visited=visited,
            queue=queue,
            max_states=max_states,
        )
        if fail is not None:
            return fail
    if len(visited) < min_states:
        return {
            "passed": False,
            "states_explored": len(visited),
            "max_depth": max_depth,
            "violated_invariant": "min_states_floor",
            "trace": None,
            "detail": f"explored {len(visited)} state(s), below min_states floor {min_states}",
        }
    return {
        "passed": True,
        "states_explored": len(visited),
        "max_depth": max_depth,
        "violated_invariant": None,
        "trace": None,
        "detail": (
            f"all {len(invariants)} invariant(s) held across {len(visited)} reachable state(s)"
            f" (depth={max_depth})"
        ),
    }


def _bfs_fail(
    model_name: str,
    invariant: str,
    *,
    steps: list[dict[str, object]],
    states_explored: int,
    detail: str,
) -> dict[str, object]:
    return {
        "passed": False,
        "states_explored": states_explored,
        "max_depth": max(len(steps) - 1, 0),
        "violated_invariant": invariant,
        "trace": {
            "model": model_name,
            "invariant": invariant,
            "seed": None,
            "steps": steps,
        },
        "detail": detail,
    }


def _expand_bfs_node(  # noqa: PLR0913 # -- BFS step context
    *,
    model_name: str,
    state: dict[str, ExprValue],
    path: list[dict[str, object]],
    actions: Sequence[Mapping[str, object]],
    invariants: Sequence[tuple[str, str]],
    visited: set[str],
    queue: deque[tuple[dict[str, ExprValue], list[dict[str, object]]]],
    max_states: int,
) -> dict[str, object] | None:
    for action in actions:
        if not _as_bool(eval_expr(str(action["guard"]), state)):
            continue
        next_state = dict(state)
        for var, rhs in cast("list[tuple[str, str]]", action["updates"]):
            next_state[var] = eval_expr(rhs, state)
        key = _state_key(next_state)
        if key in visited:
            continue
        if len(visited) >= max_states:
            break
        visited.add(key)
        step_entry: dict[str, object] = {
            "step": len(path),
            "action": str(action["name"]),
            "state": _state_str_map(next_state),
        }
        next_path: list[dict[str, object]] = [*path, step_entry]
        if (viol := _violated_invariant(invariants, next_state)) is not None:
            detail = (
                f"invariant '{viol}' violated after action '{action['name']}'"
                f" ({len(visited)} states explored)"
            )
            return _bfs_fail(
                model_name,
                viol,
                steps=next_path,
                states_explored=len(visited),
                detail=detail,
            )
        queue.append((next_state, next_path))
    return None


def scan_proof_text(text: str, allowed_axioms: Sequence[str] = ()) -> list[str]:
    allowed = set(allowed_axioms)
    findings: list[str] = []
    in_block = False
    for line_no, raw_line in enumerate(text.splitlines(), start=1):
        cleaned, in_block = _strip_proof_line(raw_line, in_block=in_block)
        words = IDENT_RE.findall(cleaned)
        for idx, word in enumerate(words):
            if word in {"sorry", "admit"}:
                findings.append(f"line {line_no}: forbidden proof escape '{word}'")
            elif word == "axiom":
                axiom_name = words[idx + 1] if idx + 1 < len(words) else "<unnamed>"
                if axiom_name not in allowed:
                    findings.append(
                        f"line {line_no}: unapproved axiom '{axiom_name}' not in allowed_axioms"
                    )
    return findings


def _strip_proof_line(line: str, *, in_block: bool) -> tuple[str, bool]:
    out: list[str] = []
    idx = 0
    while idx < len(line):
        if in_block:
            if line[idx : idx + 2] == "-/":
                in_block = False
                idx += 2
            else:
                idx += 1
        elif line[idx : idx + 2] == "/-":
            in_block = True
            idx += 2
        elif line[idx : idx + 2] == "--" or line[idx] == "#":
            break
        else:
            out.append(line[idx])
            idx += 1
    return "".join(out), in_block


def _compute_cache_key(root: Path, model: ModelEntry, prover_cmd: str) -> str:
    lines = [
        f"name={model.name}",
        f"backend={model.backend}",
        f"prover_cmd={prover_cmd}",
        f"prover_version={model.prover_version}",
        f"min_states={model.min_states}",
        f"max_states={model.max_states}",
        f"differential_cmd={model.differential_cmd}",
        f"allowed_axioms={','.join(model.allowed_axioms)}",
    ]
    for rel in sorted({model.spec, *model.mirrors}):
        target = root / rel
        data = target.read_bytes() if target.is_file() else b""
        lines.append(f"file:{rel}:{hashlib.sha256(data).hexdigest()}")
    payload = ("\n".join(lines) + "\n").encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def load_cache(root: Path) -> dict[str, dict[str, object]]:
    path = root / CACHE_PATH
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    entries = raw.get("entries") if isinstance(raw, dict) else None
    if not isinstance(entries, dict):
        return {}
    return {str(k): v for k, v in entries.items() if isinstance(v, dict)}


def save_cache(root: Path, entries: Mapping[str, Mapping[str, object]]) -> None:
    path = root / CACHE_PATH
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {"version": CACHE_VERSION, "entries": dict(entries)}
    path.write_text(json.dumps(payload, separators=(",", ":")) + "\n", encoding="utf-8")


def _run_external_prover(root: Path, model_name: str, cmd: str) -> dict[str, object]:
    proc = subprocess.run(cmd, shell=True, cwd=root, capture_output=True, text=True, check=False)  # noqa: S602 # -- configured verifier command
    metrics = dict(METRIC_RE.findall(proc.stdout))
    states = int(metrics.get("states", "1"))
    depth = int(metrics.get("depth", "0"))
    if proc.returncode == 0:
        return {
            "passed": True,
            "states_explored": states,
            "max_depth": depth,
            "violated_invariant": None,
            "trace": None,
            "detail": f"external prover exited 0 (states={states})",
        }
    trace = _try_parse_trace(proc.stdout, default_model=model_name)
    inv = (
        str(trace["invariant"])
        if trace is not None and trace.get("invariant") is not None
        else "external_prover_failure"
    )
    return {
        "passed": False,
        "states_explored": states,
        "max_depth": depth,
        "violated_invariant": inv,
        "trace": trace,
        "detail": f"external prover failed (exit={proc.returncode})",
    }


def _evaluate_model(
    root: Path, model: ModelEntry, *, spec_text: str, prover_cmd: str
) -> dict[str, object]:
    if prover_cmd.strip():
        return _run_external_prover(root, model.name, prover_cmd)
    if model.backend == "theorem-proof":
        return _evaluate_proof_model(root, model, spec_text)
    if model.backend == "deterministic-sim":
        return _evaluate_dst_model(spec_text)
    spec = parse_toml_spec(spec_text, model.max_states)
    return run_bfs_check(model.name, spec, min_states=model.min_states)


def _evaluate_proof_model(root: Path, model: ModelEntry, spec_text: str) -> dict[str, object]:
    findings = scan_proof_text(spec_text, model.allowed_axioms)
    if findings:
        return {
            "passed": False,
            "states_explored": 1,
            "max_depth": 0,
            "violated_invariant": "proof_soundness",
            "trace": None,
            "detail": "; ".join(findings),
        }
    if model.differential_cmd.strip():
        proc = subprocess.run(  # noqa: S602 # -- configured differential check command
            model.differential_cmd,
            shell=True,
            cwd=root,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            return {
                "passed": False,
                "states_explored": 1,
                "max_depth": 0,
                "violated_invariant": "differential_check",
                "trace": None,
                "detail": f"differential check failed (exit={proc.returncode})",
            }
    return {
        "passed": True,
        "states_explored": 1,
        "max_depth": 0,
        "violated_invariant": None,
        "trace": None,
        "detail": "proof contains zero escapes and only approved axioms",
    }


def _evaluate_dst_model(spec_text: str) -> dict[str, object]:
    try:
        parsed = tomllib.loads(spec_text)
    except tomllib.TOMLDecodeError as exc:
        msg = f"invalid DST spec: {exc}"
        raise FormalError(msg) from exc
    report = dst.run_suite(
        scenario=str(parsed.get("scenario", "all")),
        seeds=_opt_int(parsed, "seeds", 16),
        inject_bug=bool(parsed.get("inject_bug", False)),
    )
    outcomes = cast("list[dict[str, object]]", report["outcomes"])
    failing = next((item for item in outcomes if not item["passed"]), None)
    trace = (
        {
            "model": failing["scenario"],
            "invariant": failing["violated_invariant"],
            "seed": failing["failing_seed"],
            "steps": failing["trace"],
        }
        if failing is not None
        else None
    )
    return {
        "passed": bool(report["passed"]),
        "states_explored": int(str(report["total_seeds"])),
        "max_depth": len(cast("list[object]", failing["trace"])) - 1 if failing else 0,
        "violated_invariant": failing["violated_invariant"] if failing else None,
        "trace": trace,
        "detail": (
            f"DST passed across {report['total_seeds']} seed(s)"
            if report["passed"]
            else str(failing["detail"])
            if failing
            else ""
        ),
    }


def _synthesize_fault(model: ModelEntry, spec_text: str) -> str:
    if model.backend == "theorem-proof":
        return f"{spec_text}\ntheorem planted_bite_fault : True := by\n  sorry\n"
    if model.backend == "deterministic-sim":
        if "inject_bug = false" in spec_text:
            return spec_text.replace("inject_bug = false", "inject_bug = true")
        return f"{spec_text}\ninject_bug = true\n"
    return f'{spec_text}\n[[invariant]]\nname = "planted_bite_violation"\nexpr = "1 == 0"\n'


@dataclass(frozen=True)
class CheckOptions:
    manifest_path: Path | None = None
    model_filter: str | None = None
    prover_cmd_override: str | None = None
    no_cache: bool = False
    prove_bite: bool = False


def run_check(root: Path, *, options: CheckOptions | None = None) -> dict[str, object]:
    opts = options or CheckOptions()
    models = load_manifest(opts.manifest_path or (root / MANIFEST_PATH))
    cache = load_cache(root)
    cache_dirty = False
    results: list[dict[str, object]] = []
    for model in models:
        if opts.model_filter is not None and model.name != opts.model_filter:
            continue
        effective_prover = (
            opts.prover_cmd_override if opts.prover_cmd_override is not None else model.prover_cmd
        )
        cache_key = _compute_cache_key(root, model, effective_prover)
        spec_text = (root / model.spec).read_text(encoding="utf-8")
        if not opts.no_cache and not opts.prove_bite and cache_key in cache:
            hit = cache[cache_key]
            outcome: dict[str, object] = {
                "passed": bool(hit.get("passed", False)),
                "states_explored": int(str(hit.get("states_explored", 0))),
                "max_depth": int(str(hit.get("max_depth", 0))),
                "violated_invariant": hit.get("violated_invariant"),
                "trace": None,
                "detail": str(hit.get("detail", "")),
            }
            cached = True
        else:
            outcome = _evaluate_model(root, model, spec_text=spec_text, prover_cmd=effective_prover)
            cache[cache_key] = {
                "name": model.name,
                "backend": model.backend,
                "passed": outcome["passed"],
                "states_explored": outcome["states_explored"],
                "max_depth": outcome["max_depth"],
                "violated_invariant": outcome["violated_invariant"],
                "detail": outcome["detail"],
            }
            cache_dirty = True
            cached = False
        bite_verified = _maybe_prove_bite(
            root,
            model,
            outcome,
            spec_text=spec_text,
            prover_cmd=effective_prover,
            prove_bite=opts.prove_bite,
        )
        results.append(
            {
                "name": model.name,
                "backend": model.backend,
                "passed": outcome["passed"],
                "cached": cached,
                "cache_key": cache_key,
                "states_explored": outcome["states_explored"],
                "max_depth": outcome["max_depth"],
                "violated_invariant": outcome["violated_invariant"],
                "detail": outcome["detail"],
                "bite_verified": bite_verified,
                "trace": outcome["trace"],
            }
        )
    if not results:
        msg = "no matching model found in manifest"
        raise FormalError(msg)
    if cache_dirty:
        save_cache(root, cache)
    return {"passed": all(bool(r["passed"]) for r in results), "results": results}


def _maybe_prove_bite(  # noqa: PLR0913 # -- bite verification context
    root: Path,
    model: ModelEntry,
    outcome: dict[str, object],
    *,
    spec_text: str,
    prover_cmd: str,
    prove_bite: bool,
) -> bool | None:
    if not prove_bite or not outcome["passed"]:
        return None
    fault_text = (
        (root / model.planted_fault_spec).read_text(encoding="utf-8")
        if model.planted_fault_spec.strip()
        else _synthesize_fault(model, spec_text)
    )
    fault_outcome = _evaluate_model(root, model, spec_text=fault_text, prover_cmd=prover_cmd)
    if fault_outcome["passed"]:
        outcome["passed"] = False
        outcome["violated_invariant"] = "model_bite_failed"
        outcome["detail"] = "model bite failed: planted violation was not caught by formal check"
        return False
    return True


def _parse_text_counterexample(
    text: str, *, default_model: str = "model"
) -> dict[str, object] | None:
    invariant: str | None = None
    steps: list[dict[str, object]] = []
    current_action: str | None = None
    current_state: dict[str, str] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if "Invariant " in line and line.endswith(" is violated."):
            invariant = line.split("Invariant ", 1)[1].removesuffix(" is violated.").strip()
        if line.startswith("State ") and ":" in line:
            if current_action is not None:
                steps.append({"step": len(steps), "action": current_action, "state": current_state})
                current_state = {}
            after_colon = line.split(":", 1)[1].strip()
            label = after_colon.strip("<>").split()[0] if after_colon else "Step"
            current_action = "Init" if label == "Initial" else label
        elif current_action is not None and line.startswith("/\\") and "=" in line:
            lhs, rhs = line[2:].split("=", 1)
            current_state[lhs.strip()] = rhs.strip()
    if current_action is not None:
        steps.append({"step": len(steps), "action": current_action, "state": current_state})
    if not steps:
        return None
    return {"model": default_model, "invariant": invariant, "seed": None, "steps": steps}


def _try_parse_trace(text: str, *, default_model: str = "model") -> dict[str, object] | None:
    try:
        return parse_trace(text, default_model=default_model)
    except FormalError:
        return None


def parse_trace(text: str, *, default_model: str = "model") -> dict[str, object]:
    stripped = text.strip()
    if not stripped:
        msg = "empty trace input"
        raise FormalError(msg)
    if stripped.startswith("{"):
        return _parse_json_trace(stripped, default_model=default_model)
    parsed = _parse_text_counterexample(stripped, default_model=default_model)
    if parsed is None:
        msg = "could not parse trace as JSON or state-machine counterexample"
        raise FormalError(msg)
    return parsed


def _parse_json_trace(text: str, *, default_model: str) -> dict[str, object]:
    try:
        raw = json.loads(text)
    except ValueError as exc:
        msg = f"invalid trace JSON: {exc}"
        raise FormalError(msg) from exc
    raw_steps = raw.get("steps") or raw.get("trace") or raw.get("states")
    if not isinstance(raw_steps, list) or not raw_steps:
        msg = "JSON trace must contain a non-empty 'steps', 'trace', or 'states' array"
        raise FormalError(msg)
    steps: list[dict[str, object]] = []
    for idx, item in enumerate(raw_steps):
        if not isinstance(item, dict):
            continue
        action = str(item.get("action") or ("Init" if idx == 0 else f"step_{idx}"))
        raw_state = item.get("state", item)
        state = (
            {str(k): str(v) for k, v in raw_state.items()} if isinstance(raw_state, dict) else {}
        )
        steps.append({"step": idx, "action": action, "state": state})
    if not steps:
        msg = "trace contains zero valid steps"
        raise FormalError(msg)
    return {
        "model": str(raw.get("model", default_model)),
        "invariant": raw.get("invariant"),
        "seed": raw.get("seed"),
        "steps": steps,
    }


def render_mermaid_statechart(trace: Mapping[str, object]) -> str:
    steps = cast("list[dict[str, object]]", trace["steps"])
    inv = str(trace.get("invariant") or "invariant")
    lines = ["stateDiagram-v2"]
    last_idx = len(steps) - 1
    for idx, step in enumerate(steps):
        node = f"S{idx}"
        state = cast("dict[str, str]", step["state"])
        summary = ", ".join(f"{k}={v}" for k, v in sorted(state.items())).replace('"', "'")
        suffix = f" [VIOLATES {inv}]" if idx == last_idx else ""
        lines.append(f'    state "{node}: {summary}{suffix}" as {node}')
        if idx == 0:
            lines.append(f"    [*] --> {node}: {step['action']}")
        else:
            lines.append(f"    S{idx - 1} --> {node}: {step['action']}")
    lines.append(f"    S{last_idx} --> [*]")
    return "\n".join(lines) + "\n"


def render_regression_stub(trace: Mapping[str, object]) -> str:
    raw_model = str(trace.get("model") or "model")
    slug = re.sub(r"[^a-z0-9]+", "_", raw_model.lower()).strip("_") or "model"
    inv = str(trace.get("invariant") or "invariant")
    steps = cast("list[dict[str, object]]", trace["steps"])
    lines = [f"def test_formal_counterexample_{slug}() -> None:", "    trace = ["]
    for step in steps:
        state = cast("dict[str, str]", step["state"])
        summary = ", ".join(f"{k}={v}" for k, v in sorted(state.items())).replace('"', "'")
        lines.append(f'        ("{step["action"]}", "{summary}"),')
    lines.append("    ]")
    if (seed := trace.get("seed")) is not None:
        lines.append(f"    seed = {seed}")
        lines.append("    assert seed >= 0")
    lines.append(f"    assert len(trace) == {len(steps)}")
    lines.append(
        f"    raise AssertionError(\"formal invariant '{inv}' violated at step {len(steps) - 1}\")"
    )
    return "\n".join(lines) + "\n"


def write_first_trace(report: Mapping[str, object], dest: Path) -> bool:
    results = cast("list[dict[str, object]]", report["results"])
    trace = next((r["trace"] for r in results if r.get("trace") is not None), None)
    if trace is None:
        return False
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(trace, separators=(",", ":")) + "\n", encoding="utf-8")
    return True


def format_check_text(report: Mapping[str, object]) -> str:
    results = cast("list[dict[str, object]]", report["results"])
    status = "pass" if report["passed"] else "fail"
    lines = [f"ratchet formal check: {status} (models={len(results)})"]
    for res in results:
        tag = "PASS" if res["passed"] else "FAIL"
        cache_note = " [cached]" if res["cached"] else ""
        lines.append(
            f"  [{tag}] {res['name']} ({res['backend']}){cache_note}: "
            f"{res['detail']} (states={res['states_explored']})"
        )
        if isinstance(res.get("trace"), dict):
            chart = render_mermaid_statechart(cast("Mapping[str, object]", res["trace"]))
            lines.extend(f"    {line}" for line in chart.splitlines())
    return "\n".join(lines) + "\n"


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
    parser = argparse.ArgumentParser(prog="formal.py")
    sub = parser.add_subparsers(dest="command", required=True)

    init_p = sub.add_parser("init")
    init_p.add_argument("--root", type=Path, default=Path())
    init_p.add_argument("--backend", default="state-machine-spec")
    init_p.add_argument("--name", default="model")
    init_p.add_argument("--force", action="store_true")
    init_p.add_argument("--json", action="store_true")
    init_p.add_argument("--offline", action="store_true")

    check_p = sub.add_parser("check")
    check_p.add_argument("--root", type=Path, default=Path())
    check_p.add_argument("--manifest", type=Path, default=None)
    check_p.add_argument("--model", default=None)
    check_p.add_argument("--prover-cmd", default=None)
    check_p.add_argument("--no-cache", action="store_true")
    check_p.add_argument("--prove-bite", action="store_true")
    check_p.add_argument("--trace-out", type=Path, default=None)
    check_p.add_argument("--json", action="store_true")
    check_p.add_argument("--offline", action="store_true")

    trace_p = sub.add_parser("trace")
    trace_p.add_argument("--input", type=Path, required=True, dest="input_path")
    trace_p.add_argument("--out-test", type=Path, default=None)
    trace_p.add_argument("--json", action="store_true")
    trace_p.add_argument("--offline", action="store_true")

    dst_p = sub.add_parser("dst")
    dst_p.add_argument("dst_args", nargs=argparse.REMAINDER)
    return parser


def _cmd_init(options: argparse.Namespace) -> int:
    report = init_formal(
        options.root.resolve(),
        backend=options.backend,
        name=options.name,
        force=options.force,
    )
    if options.json:
        sys.stdout.write(json.dumps(report, separators=(",", ":")) + "\n")
    else:
        sys.stdout.write(
            f"initialized formal verification (backend={report['backend']})\n"
            f"  manifest: {report['manifest_path']}\n"
            f"  spec:     {report['spec_path']}\n"
        )
    return 0


def _cmd_check(options: argparse.Namespace) -> int:
    root = options.root.resolve()
    report = run_check(
        root,
        options=CheckOptions(
            manifest_path=options.manifest,
            model_filter=options.model,
            prover_cmd_override=options.prover_cmd,
            no_cache=options.no_cache,
            prove_bite=options.prove_bite,
        ),
    )
    if options.trace_out is not None:
        write_first_trace(report, options.trace_out)
    if options.json:
        public_results = [
            {k: v for k, v in item.items() if k != "trace"}
            for item in cast("list[dict[str, object]]", report["results"])
        ]
        rendered = json.dumps(
            {"passed": report["passed"], "results": public_results}, separators=(",", ":")
        )
        sys.stdout.write(rendered + "\n")
    else:
        sys.stdout.write(format_check_text(report))
    return 0 if report["passed"] else 1


def _cmd_trace(options: argparse.Namespace) -> int:
    trace = parse_trace(options.input_path.read_text(encoding="utf-8"))
    mermaid = render_mermaid_statechart(trace)
    stub = render_regression_stub(trace)
    if options.out_test is not None:
        options.out_test.parent.mkdir(parents=True, exist_ok=True)
        options.out_test.write_text(stub, encoding="utf-8")
    if options.json:
        payload = {
            "model": trace["model"],
            "invariant": trace["invariant"],
            "mermaid": mermaid,
            "regression_test": stub,
        }
        sys.stdout.write(json.dumps(payload, separators=(",", ":")) + "\n")
    else:
        sys.stdout.write(f"```mermaid\n{mermaid}```\n{stub}")
    return 0


DEEP_SUBCOMMANDS = frozenset({"trace-check", "policy", "refine", "conservation"})


def _dispatch_local(options: argparse.Namespace) -> int:
    if options.command == "init":
        return _cmd_init(options)
    if options.command == "check":
        return _cmd_check(options)
    return _cmd_trace(options)


def main(argv: Sequence[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv[1:])
    if raw and raw[0] == "dst":
        return dst.main(["dst.py", *raw[1:]])
    if raw and raw[0] in DEEP_SUBCOMMANDS:
        import formal_deep  # noqa: PLC0415 # -- avoids circular import at module load

        return formal_deep.main(["formal_deep.py", *raw])
    options = _build_parser().parse_args(raw)
    if not options.offline and getattr(options, "root", None) in {None, Path()}:
        native_code = _delegate_native(options.command, raw[1:])
        if native_code is not None:
            return native_code
    try:
        return _dispatch_local(options)
    except (FormalError, dst.DstError, OSError) as exc:
        sys.stderr.write(f"formal: {exc}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
