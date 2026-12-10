#!/usr/bin/env python3
from __future__ import annotations

import argparse
import ast
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib

if TYPE_CHECKING:
    from collections.abc import Sequence

ZERO_ASSERTION = "zero-assertion"
SELF_COMPARISON = "self-comparison"
EARLY_RETURN_SKIP = "early-return-skip"
MOCK_ONLY = "mock-only"
GROUND_TRUTH_MUTATED = "ground-truth-mutated"
PARSE_ERROR = "parse-error"

GROUND_TRUTH_PARTS = ("tests", "ground-truth")
DEFAULT_MAX_SIMILARITY = 0.75
DEFAULT_SHINGLE_SIZE = 5
MIN_EQ_ARGS = 2

PYTHON_SUFFIXES = frozenset({".py"})
BRACE_SUFFIXES = frozenset(
    {
        ".ts",
        ".tsx",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        ".rs",
        ".go",
        ".kt",
        ".cs",
        ".cpp",
        ".cc",
        ".c",
        ".swift",
        ".zig",
    }
)
COPY_IGNORE = frozenset(
    {
        ".git",
        "__pycache__",
        ".venv",
        ".mypy_cache",
        ".ruff_cache",
        "node_modules",
        "target",
        ".ratchet",
    }
)

PY_MOCK_ASSERT_CALLS = frozenset(
    {
        "assert_called",
        "assert_called_once",
        "assert_called_with",
        "assert_called_once_with",
        "assert_any_call",
        "assert_has_calls",
        "assert_not_called",
    }
)
PY_MOCK_ATTRS = frozenset(
    {
        "called",
        "call_count",
        "call_args",
        "call_args_list",
        "mock_calls",
        "method_calls",
    }
)
PY_ERROR_GUARD_CALLS = frozenset(
    {
        "raises",
        "assertRaises",
        "assertRaisesRegex",
        "expect_error",
        "expect_raises",
        "warns",
        "fail",
    }
)
PY_EQ_ASSERT_CALLS = frozenset(
    {
        "assertEqual",
        "assert_equal",
        "assertIs",
        "assert_is",
        "assertAlmostEqual",
    }
)
PY_TRUE_ASSERT_CALLS = frozenset({"assertTrue", "assert_true"})
PY_FALSE_ASSERT_CALLS = frozenset({"assertFalse", "assert_false"})
PY_SKIP_CALLS = frozenset({"skip", "skipTest"})
PY_SKIP_IF_CALLS = frozenset({"skipIf", "skipif"})

TICKET_OR_OWNER_RE = re.compile(r"(?:#\d+|[A-Z][A-Z0-9]+-\d+|owner:\s*\S+)")

BRACE_TEST_RE = re.compile(
    r"(?:^|[;\n])[ \t]*(?P<attrs>(?:#\[[^\]]+\][ \t]*\n?[ \t]*)*)"
    r"(?:"
    r"(?:export[ \t]+)?(?:async[ \t]+)?(?P<call_kind>test|it)(?:\.(?P<call_mod>skip|only))?"
    r"[ \t]*\([ \t]*['\"`](?P<call_name>[^'\"`]+)['\"`][ \t]*,[ \t]*"
    r"(?:async[ \t]*)?(?:\([^)]*\)|[A-Za-z_]\w*)[ \t]*=>[ \t]*\{"
    r"|"
    r"(?:export[ \t]+)?(?:async[ \t]+)?(?P<fn_kind>test|it)(?:\.(?P<fn_mod>skip|only))?"
    r"[ \t]*\([ \t]*['\"`](?P<fn_label>[^'\"`]+)['\"`][ \t]*,[ \t]*"
    r"(?:async[ \t]*)?function[ \t]*\([^)]*\)[ \t]*\{"
    r"|"
    r"(?:pub[ \t]+)?(?:async[ \t]+)?fn[ \t]+(?P<fn_name>[A-Za-z_]\w*)[ \t]*\([^)]*\)[^{]*\{"
    r"|"
    r"func[ \t]+(?P<go_name>Test[A-Za-z0-9_]+)[ \t]*\([^)]*\)[ \t]*\{"
    r")",
    re.MULTILINE,
)
BRACE_MOCK_RE = re.compile(
    r"\.(?:toHaveBeenCalled\w*|toHaveBeenLastCalledWith|toHaveBeenNthCalledWith"
    r"|toHaveReturned\w*|assert_called\w*|assert_not_called)\s*\("
)
BRACE_OBSERVABLE_RE = re.compile(
    r"\bassert(?:_eq|_ne|_matches)?!?\s*\("
    r"|\bexpect\s*\([^)]*\)\s*\.(?:not\s*\.)?"
    r"(?!toHaveBeenCalled|toHaveBeenLastCalledWith|toHaveBeenNthCalledWith|toHaveReturned)\w+\s*\("
    r"|\bt\.(?:Error|Fatal)\w*\s*\("
    r"|\brequire\.\w+\s*\("
    r"|\bexpect_error\s*\("
    r"|\bshould\b"
)
BRACE_SKIP_CALL_RE = re.compile(r"\bt\.Skip(?:f|Now)?\s*\((?P<args>[^)]*)\)")
_BRACE_EXPR = r"(?:[^(),\n]|\([^()\n]*\))+?"
_BRACE_EQ_ARG = r"(?:[^()\n]|\([^()\n]*\))+?"
BRACE_SELF_EQ_RE = re.compile(
    rf"\b(?:assert_eq!?|assertEqual|assert_equal)\s*\(\s*(?P<lhs>{_BRACE_EXPR})\s*,\s*(?P<rhs>{_BRACE_EXPR})\s*\)"
    rf"|\bexpect\s*\(\s*(?P<elhs>{_BRACE_EQ_ARG})\s*\)\s*\.(?:toBe|toEqual|toStrictEqual)\s*\(\s*(?P<erhs>{_BRACE_EQ_ARG})\s*\)"
    rf"|\bassert!?\s*\(\s*(?P<clhs>(?:[^=!<>()\n]|\([^()\n]*\))+?)\s*(?:===|==|<=|>=)\s*(?P<crhs>{_BRACE_EQ_ARG})\s*\)"
)
BRACE_CONST_TRUE_RE = re.compile(r"\bassert!?\s*\(\s*true\s*\)")

GENERIC_KEYWORDS = frozenset(
    {
        "if",
        "else",
        "elif",
        "for",
        "while",
        "return",
        "def",
        "fn",
        "func",
        "function",
        "match",
        "switch",
        "case",
        "break",
        "continue",
        "try",
        "catch",
        "except",
        "throw",
        "raise",
        "and",
        "or",
        "not",
        "in",
        "true",
        "false",
        "null",
        "none",
        "let",
        "const",
        "var",
        "mut",
    }
)
GENERIC_TOKEN_RE = re.compile(
    r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|`(?:\\.|[^`\\])*`'
    r"|\b\d+(?:\.\d+)?\b"
    r"|\b[A-Za-z_]\w*\b"
    r"|===|!==|==|!=|<=|>=|&&|\|\||->|=>|\+=|-=|\*=|/=|[+\-*/%<>=!&|^~?:;,.(){}\[\]]"
)
ORACLE_GENERIC_MUTATIONS: tuple[tuple[re.Pattern[str], str, str], ...] = (
    (re.compile(r"==="), "!==", "=== -> !=="),
    (re.compile(r"!=="), "===", "!== -> ==="),
    (re.compile(r"=="), "!=", "== -> !="),
    (re.compile(r"!="), "==", "!= -> =="),
    (re.compile(r"<="), ">", "<= -> >"),
    (re.compile(r">="), "<", ">= -> <"),
    (re.compile(r"\btrue\b"), "false", "true -> false"),
    (re.compile(r"\bfalse\b"), "true", "false -> true"),
)
PY_CMP_SWAPS: tuple[tuple[type[ast.cmpop], str, str], ...] = (
    (ast.Eq, "==", "!="),
    (ast.NotEq, "!=", "=="),
    (ast.LtE, "<=", ">"),
    (ast.GtE, ">=", "<"),
    (ast.Lt, "<", ">="),
    (ast.Gt, ">", "<="),
    (ast.Is, "is", "is not"),
    (ast.IsNot, "is not", "is"),
)
PY_BINOP_SWAPS: tuple[tuple[type[ast.operator], str, str], ...] = (
    (ast.Add, "+", "-"),
    (ast.Sub, "-", "+"),
    (ast.Mult, "*", "+"),
)


@dataclass(frozen=True)
class Finding:
    path: str
    line: int
    kind: str
    test_name: str
    detail: str

    def to_dict(self) -> dict[str, object]:
        return {
            "path": self.path,
            "line": self.line,
            "kind": self.kind,
            "test_name": self.test_name,
            "detail": self.detail,
        }


@dataclass(frozen=True)
class IndependenceResult:
    oracle: str
    impl: str
    similarity: float
    max_similarity: float
    passed: bool
    mode: str
    error: str | None = None

    def to_dict(self) -> dict[str, object]:
        return {
            "oracle": self.oracle,
            "impl": self.impl,
            "similarity": self.similarity,
            "max_similarity": self.max_similarity,
            "passed": self.passed,
            "mode": self.mode,
            "error": self.error,
        }


@dataclass(frozen=True)
class VerifyOracleResult:
    oracle: str
    passed: bool
    mutation: str | None
    detail: str

    def to_dict(self) -> dict[str, object]:
        return {
            "oracle": self.oracle,
            "passed": self.passed,
            "mutation": self.mutation,
            "detail": self.detail,
        }


def is_ground_truth(path: Path) -> bool:
    parts = path.parts
    return any(parts[idx : idx + 2] == GROUND_TRUTH_PARTS for idx in range(len(parts) - 1))


def _ast_equal(left: ast.AST, right: ast.AST) -> bool:
    return ast.dump(left, include_attributes=False) == ast.dump(right, include_attributes=False)


def _is_always_truthy(node: ast.AST) -> bool:
    if isinstance(node, ast.Constant):
        return bool(node.value)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
        return _is_always_falsy(node.operand)
    return False


def _is_always_falsy(node: ast.AST) -> bool:
    if isinstance(node, ast.Constant):
        return not bool(node.value)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
        return _is_always_truthy(node.operand)
    return False


def _is_self_comparison(node: ast.AST) -> bool:
    if not isinstance(node, ast.Compare):
        return False
    operands = [node.left, *node.comparators]
    return any(
        isinstance(op, (ast.Eq, ast.Is, ast.LtE, ast.GtE)) and _ast_equal(left, right)
        for left, op, right in zip(operands[:-1], node.ops, operands[1:], strict=True)
    )


def _is_tautological_bool_or(node: ast.AST) -> bool:
    if not (isinstance(node, ast.BoolOp) and isinstance(node.op, ast.Or)):
        return False
    if any(_is_always_truthy(value) for value in node.values):
        return True
    negated = [
        value.operand
        for value in node.values
        if isinstance(value, ast.UnaryOp) and isinstance(value.op, ast.Not)
    ]
    return any(_ast_equal(neg, other) for neg in negated for other in node.values)


def _self_comparison_reason(node: ast.AST) -> str | None:
    if _is_always_truthy(node):
        return "tautological constant assertion"
    if _is_self_comparison(node):
        return "self-comparison assertion"
    if _is_tautological_bool_or(node):
        return "tautological boolean disjunction"
    return None


def _call_name(func: ast.expr) -> str:
    if isinstance(func, ast.Name):
        return func.id
    if isinstance(func, ast.Attribute):
        return func.attr
    return ""


def _is_mock_only_expr(node: ast.AST) -> bool:
    has_mock_attr = False
    for child in ast.walk(node):
        if isinstance(child, ast.Attribute) and child.attr in PY_MOCK_ATTRS:
            has_mock_attr = True
        elif isinstance(child, ast.Call):
            return False
    if not has_mock_attr:
        return False
    mock_roots = {
        id(child.value)
        for child in ast.walk(node)
        if isinstance(child, ast.Attribute) and child.attr in PY_MOCK_ATTRS
    }
    return not any(
        isinstance(child, ast.Name) and id(child) not in mock_roots for child in ast.walk(node)
    )


def _extract_reason(call: ast.Call, *, skip_if: bool) -> str:
    for kw in call.keywords:
        if (
            kw.arg == "reason"
            and isinstance(kw.value, ast.Constant)
            and isinstance(kw.value.value, str)
        ):
            return kw.value.value
    idx = 1 if skip_if else 0
    if len(call.args) > idx:
        arg = call.args[idx]
        if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
            return arg.value
    return ""


def _is_allowed_skip_reason(reason: str, allow_reasons: Sequence[str]) -> bool:
    if TICKET_OR_OWNER_RE.search(reason) is not None:
        return True
    return any(allowed in reason for allowed in allow_reasons if allowed)


def _skip_decorator_findings(
    label: str, fn: ast.FunctionDef | ast.AsyncFunctionDef, allow_reasons: Sequence[str]
) -> list[Finding]:
    findings: list[Finding] = []
    for dec in fn.decorator_list:
        if isinstance(dec, ast.Call):
            name = _call_name(dec.func)
            is_uncond = name in PY_SKIP_CALLS
            is_cond_true = (
                name in PY_SKIP_IF_CALLS and bool(dec.args) and _is_always_truthy(dec.args[0])
            )
            if (is_uncond or is_cond_true) and not _is_allowed_skip_reason(
                _extract_reason(dec, skip_if=is_cond_true), allow_reasons
            ):
                findings.append(
                    Finding(
                        label,
                        dec.lineno,
                        EARLY_RETURN_SKIP,
                        fn.name,
                        "unconditional skip decorator without ticket or owner",
                    )
                )
        elif _call_name(dec) in PY_SKIP_CALLS:
            findings.append(
                Finding(
                    label,
                    dec.lineno,
                    EARLY_RETURN_SKIP,
                    fn.name,
                    "unconditional skip decorator without ticket or owner",
                )
            )
    return findings


def _stmt_has_assertion(stmt: ast.stmt) -> bool:
    for node in ast.walk(stmt):
        if isinstance(node, ast.Assert):
            return True
        if isinstance(node, ast.Call):
            name = _call_name(node.func)
            if (
                name in PY_MOCK_ASSERT_CALLS
                or name in PY_ERROR_GUARD_CALLS
                or name.startswith("assert")
            ):
                return True
    return False


def _early_return_line(stmts: Sequence[ast.stmt]) -> int | None:
    for stmt in stmts:
        if isinstance(stmt, ast.Return):
            return stmt.lineno
        if isinstance(stmt, ast.If) and _is_always_truthy(stmt.test):
            found = _early_return_line(stmt.body)
            if found is not None:
                return found
        if _stmt_has_assertion(stmt):
            return None
    return None


def _call_tautology_reason(name: str, args: Sequence[ast.expr]) -> str | None:
    if name in PY_EQ_ASSERT_CALLS and len(args) >= MIN_EQ_ARGS and _ast_equal(args[0], args[1]):
        return f"self-comparison in {name}()"
    if name in PY_TRUE_ASSERT_CALLS and args and _is_always_truthy(args[0]):
        return f"tautological constant in {name}()"
    if name in PY_FALSE_ASSERT_CALLS and args and _is_always_falsy(args[0]):
        return f"tautological constant in {name}()"
    return None


def _iter_test_functions(tree: ast.Module) -> list[ast.FunctionDef | ast.AsyncFunctionDef]:
    found: list[ast.FunctionDef | ast.AsyncFunctionDef] = []
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith(
            "test_"
        ):
            found.append(node)
        elif isinstance(node, ast.ClassDef):
            found.extend(
                item
                for item in node.body
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef))
                and item.name.startswith("test_")
            )
    return found


def _inspect_py_call(
    label: str,
    fn_name: str,
    node: ast.Call,
    *,
    allow_reasons: Sequence[str],
) -> tuple[int, int, Finding | None]:
    name = _call_name(node.func)
    if name in PY_SKIP_CALLS:
        if _is_allowed_skip_reason(_extract_reason(node, skip_if=False), allow_reasons):
            return 0, 0, None
        return (
            0,
            0,
            Finding(
                label,
                node.lineno,
                EARLY_RETURN_SKIP,
                fn_name,
                f"unconditional {name}() without ticket or owner",
            ),
        )
    if name in PY_MOCK_ASSERT_CALLS:
        return 0, 1, None
    if name in PY_ERROR_GUARD_CALLS:
        return 1, 0, None
    if name.startswith("assert"):
        reason = _call_tautology_reason(name, node.args)
        finding = (
            Finding(label, node.lineno, SELF_COMPARISON, fn_name, reason)
            if reason is not None
            else None
        )
        return 1, 0, finding
    return 0, 0, None


def _analyze_py_test(
    label: str, fn: ast.FunctionDef | ast.AsyncFunctionDef, allow_reasons: Sequence[str]
) -> list[Finding]:
    findings = _skip_decorator_findings(label, fn, allow_reasons)
    early_line = _early_return_line(fn.body)
    if early_line is not None:
        findings.append(
            Finding(
                label, early_line, EARLY_RETURN_SKIP, fn.name, "unconditional return before assert"
            )
        )
    observable = 0
    mock_only = 0
    for node in ast.walk(fn):
        if isinstance(node, ast.Assert):
            if (reason := _self_comparison_reason(node.test)) is not None:
                findings.append(Finding(label, node.lineno, SELF_COMPARISON, fn.name, reason))
            if _is_mock_only_expr(node.test):
                mock_only += 1
            else:
                observable += 1
        elif isinstance(node, ast.Call):
            obs, mocked, finding = _inspect_py_call(
                label, fn.name, node, allow_reasons=allow_reasons
            )
            observable += obs
            mock_only += mocked
            if finding is not None:
                findings.append(finding)
    if observable == 0 and mock_only > 0:
        findings.append(
            Finding(
                label,
                fn.lineno,
                MOCK_ONLY,
                fn.name,
                "test only asserts mock calls with no observable state or output assertion",
            )
        )
    elif (
        observable == 0
        and mock_only == 0
        and not any(f.kind == EARLY_RETURN_SKIP for f in findings)
    ):
        findings.append(
            Finding(label, fn.lineno, ZERO_ASSERTION, fn.name, "test has zero assertions")
        )
    return findings


def check_python_text(
    label: str, text: str, *, allow_skip_reasons: Sequence[str] = ()
) -> list[Finding]:
    try:
        tree = ast.parse(text, filename=label)
    except SyntaxError as error:
        return [Finding(label, error.lineno or 1, PARSE_ERROR, "<module>", error.msg)]
    findings: list[Finding] = []
    for fn in _iter_test_functions(tree):
        findings.extend(_analyze_py_test(label, fn, allow_skip_reasons))
    return findings


BRACE_COMMENT_OR_STR_RE = re.compile(
    r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|`(?:\\.|[^`\\])*`'
    r"|//[^\n]*|/\*[\s\S]*?\*/"
)


@dataclass(frozen=True)
class _BraceBlock:
    label: str
    name: str
    base_line: int
    attrs: str
    modifier: str
    body: str


def _strip_brace_comments(text: str) -> str:
    def replace(match: re.Match[str]) -> str:
        raw = match.group(0)
        if raw.startswith(("//", "/*")):
            return "".join("\n" if ch == "\n" else " " for ch in raw)
        return raw

    return BRACE_COMMENT_OR_STR_RE.sub(replace, text)


def _extract_brace_body(text: str, open_index: int) -> str:
    depth = 0
    quote = ""
    index = open_index
    length = len(text)
    while index < length:
        ch = text[index]
        if quote:
            if ch == "\\" and index + 1 < length:
                index += 2
                continue
            if ch == quote:
                quote = ""
        elif ch in {"'", '"', "`"}:
            quote = ch
        elif ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[open_index + 1 : index]
        index += 1
    return text[open_index + 1 :]


def _brace_self_comparisons(block: _BraceBlock) -> list[Finding]:
    findings: list[Finding] = []
    for match in BRACE_SELF_EQ_RE.finditer(block.body):
        lhs = str(match.group("lhs") or match.group("elhs") or match.group("clhs"))
        rhs = str(match.group("rhs") or match.group("erhs") or match.group("crhs"))
        if "".join(lhs.split()) == "".join(rhs.split()):
            line = block.base_line + block.body.count("\n", 0, match.start())
            findings.append(
                Finding(block.label, line, SELF_COMPARISON, block.name, "self-comparison assertion")
            )
    for match in BRACE_CONST_TRUE_RE.finditer(block.body):
        line = block.base_line + block.body.count("\n", 0, match.start())
        findings.append(
            Finding(
                block.label,
                line,
                SELF_COMPARISON,
                block.name,
                "tautological constant assertion",
            )
        )
    return findings


def _brace_early_return_line(body: str, base_line: int) -> int | None:
    depth = 0
    for offset, raw in enumerate(body.splitlines()):
        stripped = raw.strip()
        if depth == 0 and re.match(r"^return\b", stripped):
            return base_line + offset
        if BRACE_OBSERVABLE_RE.search(stripped) or BRACE_MOCK_RE.search(stripped):
            return None
        depth += raw.count("{") - raw.count("}")
    return None


def _brace_skip_findings(block: _BraceBlock, allow_reasons: Sequence[str]) -> list[Finding]:
    findings: list[Finding] = []
    if (block.modifier == "skip" or "#[ignore]" in block.attrs) and not _is_allowed_skip_reason(
        f"{block.attrs} {block.name}", allow_reasons
    ):
        findings.append(
            Finding(
                block.label,
                block.base_line,
                EARLY_RETURN_SKIP,
                block.name,
                "unconditional skip marker without ticket or owner",
            )
        )
    for match in BRACE_SKIP_CALL_RE.finditer(block.body):
        if not _is_allowed_skip_reason(match.group("args"), allow_reasons):
            line = block.base_line + block.body.count("\n", 0, match.start())
            findings.append(
                Finding(
                    block.label,
                    line,
                    EARLY_RETURN_SKIP,
                    block.name,
                    "unconditional skip call without ticket or owner",
                )
            )
    return findings


def check_brace_text(
    label: str, text: str, *, allow_skip_reasons: Sequence[str] = ()
) -> list[Finding]:
    clean = _strip_brace_comments(text)
    findings: list[Finding] = []
    for match in BRACE_TEST_RE.finditer(clean):
        attrs = match.group("attrs") or ""
        fn_name = match.group("fn_name")
        if fn_name is not None and not (fn_name.startswith("test_") or "#[test]" in attrs):
            continue
        name = str(
            match.group("call_name") or match.group("fn_label") or fn_name or match.group("go_name")
        )
        block = _BraceBlock(
            label=label,
            name=name,
            base_line=clean.count("\n", 0, match.start()) + 1,
            attrs=attrs,
            modifier=match.group("call_mod") or match.group("fn_mod") or "",
            body=_extract_brace_body(clean, match.end() - 1),
        )
        block_findings = _brace_skip_findings(block, allow_skip_reasons)
        if (early_line := _brace_early_return_line(block.body, block.base_line)) is not None:
            block_findings.append(
                Finding(
                    label, early_line, EARLY_RETURN_SKIP, name, "unconditional return before assert"
                )
            )
        block_findings.extend(_brace_self_comparisons(block))
        has_mock = BRACE_MOCK_RE.search(block.body) is not None
        has_observable = (
            BRACE_OBSERVABLE_RE.search(block.body) is not None or "#[should_panic" in attrs
        )
        if not has_observable and has_mock:
            block_findings.append(
                Finding(
                    label,
                    block.base_line,
                    MOCK_ONLY,
                    name,
                    "test only asserts mock calls with no observable state or output assertion",
                )
            )
        elif (
            not has_observable
            and not has_mock
            and not any(f.kind == EARLY_RETURN_SKIP for f in block_findings)
        ):
            block_findings.append(
                Finding(label, block.base_line, ZERO_ASSERTION, name, "test has zero assertions")
            )
        findings.extend(block_findings)
    return findings


def _expand_targets(paths: Sequence[Path]) -> tuple[list[Path], int]:
    files: list[Path] = []
    ground_truth_skipped = 0
    for target in paths:
        if target.is_dir():
            for child in sorted(target.rglob("*")):
                if not child.is_file() or "__pycache__" in child.parts:
                    continue
                if is_ground_truth(child):
                    ground_truth_skipped += 1
                    continue
                if child.suffix in PYTHON_SUFFIXES or child.suffix in BRACE_SUFFIXES:
                    files.append(child)
        elif target.is_file():
            if is_ground_truth(target):
                ground_truth_skipped += 1
            else:
                files.append(target)
    return files, ground_truth_skipped


def check_ground_truth_immutability(root: Path, base: str) -> list[Finding]:
    out = gatelib.git(root, "diff", "--name-status", "--no-renames", "-z", base) or ""
    fields = [part for part in out.split("\0") if part]
    findings: list[Finding] = []
    for index in range(0, len(fields) - 1, 2):
        status, rel_path = fields[index], fields[index + 1]
        if status != "A" and is_ground_truth(Path(rel_path)):
            findings.append(
                Finding(
                    rel_path,
                    0,
                    GROUND_TRUTH_MUTATED,
                    "<ground-truth>",
                    f"ground-truth fixture is immutable once committed (git status {status})",
                )
            )
    return findings


def check_paths(
    paths: Sequence[Path],
    *,
    root: Path | None = None,
    allow_skip_reasons: Sequence[str] = (),
    base: str | None = None,
) -> tuple[list[Finding], int]:
    files, ground_truth_skipped = _expand_targets(paths)
    findings: list[Finding] = []
    for file_path in files:
        text = gatelib.read_text(file_path)
        if text is None:
            continue
        label = (
            file_path.resolve().relative_to(root.resolve()).as_posix()
            if root is not None and file_path.resolve().is_relative_to(root.resolve())
            else file_path.as_posix()
        )
        if file_path.suffix in PYTHON_SUFFIXES:
            findings.extend(check_python_text(label, text, allow_skip_reasons=allow_skip_reasons))
        elif file_path.suffix in BRACE_SUFFIXES:
            findings.extend(check_brace_text(label, text, allow_skip_reasons=allow_skip_reasons))
    if base is not None and root is not None:
        findings.extend(check_ground_truth_immutability(root.resolve(), base))
    return findings, ground_truth_skipped


def _py_const_token(value: object) -> str:
    if isinstance(value, bool):
        return "CONST:bool"
    if isinstance(value, (int, float)):
        return "CONST:num"
    if isinstance(value, str):
        return "CONST:str"
    return "CONST:other"


def _py_node_token(node: ast.AST) -> str:
    if isinstance(node, ast.Name):
        return "ID"
    if isinstance(node, ast.arg):
        return "ARG"
    if isinstance(node, ast.Constant):
        return _py_const_token(node.value)
    return type(node).__name__


def _py_ast_tokens(tree: ast.Module) -> list[str]:
    tokens: list[str] = []

    def walk(node: ast.AST) -> None:
        if isinstance(node, (ast.Import, ast.ImportFrom)):
            return
        if (
            isinstance(node, ast.Expr)
            and isinstance(node.value, ast.Constant)
            and isinstance(node.value.value, str)
        ):
            return
        tokens.append(_py_node_token(node))
        for child in ast.iter_child_nodes(node):
            walk(child)

    walk(tree)
    return tokens


def _generic_tokens(text: str) -> list[str]:
    stripped = re.sub(r"(?m)#[^\n]*$", "", _strip_brace_comments(text))
    tokens: list[str] = []
    for match in GENERIC_TOKEN_RE.finditer(stripped):
        tok = match.group(0)
        if tok[0] in {"'", '"', "`"}:
            tokens.append("STR")
        elif tok[0].isdigit():
            tokens.append("NUM")
        elif tok[0].isalpha() or tok[0] == "_":
            tokens.append(tok if tok.lower() in GENERIC_KEYWORDS else "ID")
        else:
            tokens.append(tok)
    return tokens


def _shingles(tokens: Sequence[str], size: int) -> set[tuple[str, ...]]:
    if not tokens:
        return set()
    if len(tokens) < size:
        return {tuple(tokens)}
    return {tuple(tokens[idx : idx + size]) for idx in range(len(tokens) - size + 1)}


def _jaccard(left: set[tuple[str, ...]], right: set[tuple[str, ...]]) -> float:
    union = left | right
    return len(left & right) / len(union) if union else 0.0


def oracle_independence(
    oracle_path: Path,
    impl_path: Path,
    *,
    max_similarity: float = DEFAULT_MAX_SIMILARITY,
    shingle_size: int = DEFAULT_SHINGLE_SIZE,
) -> IndependenceResult:
    oracle_text = gatelib.read_text(oracle_path)
    impl_text = gatelib.read_text(impl_path)
    if oracle_text is None or impl_text is None:
        missing = oracle_path if oracle_text is None else impl_path
        return IndependenceResult(
            oracle=oracle_path.as_posix(),
            impl=impl_path.as_posix(),
            similarity=0.0,
            max_similarity=max_similarity,
            passed=False,
            mode="none",
            error=f"{missing}: unreadable or missing",
        )
    mode = "tokens"
    oracle_tokens: list[str]
    impl_tokens: list[str]
    if oracle_path.suffix in PYTHON_SUFFIXES and impl_path.suffix in PYTHON_SUFFIXES:
        try:
            oracle_tokens = _py_ast_tokens(ast.parse(oracle_text))
            impl_tokens = _py_ast_tokens(ast.parse(impl_text))
            mode = "ast"
        except SyntaxError:
            oracle_tokens = _generic_tokens(oracle_text)
            impl_tokens = _generic_tokens(impl_text)
    else:
        oracle_tokens = _generic_tokens(oracle_text)
        impl_tokens = _generic_tokens(impl_text)
    similarity = round(
        _jaccard(_shingles(oracle_tokens, shingle_size), _shingles(impl_tokens, shingle_size)),
        4,
    )
    return IndependenceResult(
        oracle=oracle_path.as_posix(),
        impl=impl_path.as_posix(),
        similarity=similarity,
        max_similarity=max_similarity,
        passed=similarity <= max_similarity,
        mode=mode,
    )


def _node_span(text: str, node: ast.AST) -> tuple[int, int]:
    lines = text.splitlines(keepends=True)
    offsets = [0]
    for line in lines:
        offsets.append(offsets[-1] + len(line))
    start_line = getattr(node, "lineno", 1)
    start_col = getattr(node, "col_offset", 0)
    end_line = getattr(node, "end_lineno", start_line)
    end_col = getattr(node, "end_col_offset", start_col)
    return offsets[start_line - 1] + start_col, offsets[end_line - 1] + end_col


def _mutate_py_assert(tree: ast.Module, text: str) -> tuple[str, str] | None:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assert):
            lo, hi = _node_span(text, node.test)
            return f"{text[:lo]}not ({text[lo:hi]}){text[hi:]}", "invert assert condition"
    return None


def _mutate_py_compare(tree: ast.Module, text: str) -> tuple[str, str] | None:
    for node in ast.walk(tree):
        if isinstance(node, ast.Compare):
            lo, hi = _node_span(text, node)
            segment = text[lo:hi]
            for op_type, old_tok, new_tok in PY_CMP_SWAPS:
                if isinstance(node.ops[0], op_type) and old_tok in segment:
                    replaced = segment.replace(old_tok, new_tok, 1)
                    return (
                        f"{text[:lo]}{replaced}{text[hi:]}",
                        f"flip comparison {old_tok} -> {new_tok}",
                    )
    return None


def _mutate_py_bool(tree: ast.Module, text: str) -> tuple[str, str] | None:
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, bool):
            lo, hi = _node_span(text, node)
            replacement = "False" if node.value else "True"
            return f"{text[:lo]}{replacement}{text[hi:]}", f"flip bool -> {replacement}"
    return None


def _mutate_py_binop(tree: ast.Module, text: str) -> tuple[str, str] | None:
    for node in ast.walk(tree):
        if isinstance(node, ast.BinOp):
            lo, hi = _node_span(text, node)
            segment = text[lo:hi]
            for op_type, old_tok, new_tok in PY_BINOP_SWAPS:
                if isinstance(node.op, op_type) and old_tok in segment:
                    replaced = segment.replace(old_tok, new_tok, 1)
                    return (
                        f"{text[:lo]}{replaced}{text[hi:]}",
                        f"swap operator {old_tok} -> {new_tok}",
                    )
    return None


def _mutate_py_return(tree: ast.Module, text: str) -> tuple[str, str] | None:
    for node in ast.walk(tree):
        if isinstance(node, ast.Return) and node.value is not None:
            lo, hi = _node_span(text, node.value)
            return f"{text[:lo]}None{text[hi:]}", "replace return value with None"
    return None


_PY_MUTATORS = (
    _mutate_py_assert,
    _mutate_py_compare,
    _mutate_py_bool,
    _mutate_py_binop,
    _mutate_py_return,
)


def _mutate_py_oracle(text: str) -> tuple[str, str] | None:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return None
    for mutator in _PY_MUTATORS:
        if (result := mutator(tree, text)) is not None:
            return result
    return None


def _mutate_oracle_source(path: Path, text: str) -> tuple[str, str] | None:
    if path.suffix in PYTHON_SUFFIXES:
        mutated = _mutate_py_oracle(text)
        if mutated is not None:
            return mutated
    for pattern, replacement, desc in ORACLE_GENERIC_MUTATIONS:
        if pattern.search(text) is not None:
            return pattern.sub(replacement, text, count=1), desc
    return None


def _ignore_copy(_directory: str, names: list[str]) -> set[str]:
    return {name for name in names if name in COPY_IGNORE}


def verify_oracle(
    oracle_path: Path,
    cmd: Sequence[str],
    *,
    root: Path = Path(),
) -> VerifyOracleResult:
    resolved_root = root.resolve()
    resolved_oracle = oracle_path.resolve()
    text = gatelib.read_text(resolved_oracle)
    if text is None:
        return VerifyOracleResult(
            oracle=oracle_path.as_posix(),
            passed=False,
            mutation=None,
            detail=f"{oracle_path}: oracle file missing or unreadable",
        )
    if not cmd:
        return VerifyOracleResult(
            oracle=oracle_path.as_posix(),
            passed=False,
            mutation=None,
            detail="no verification command provided",
        )
    mutated = _mutate_oracle_source(resolved_oracle, text)
    if mutated is None:
        return VerifyOracleResult(
            oracle=oracle_path.as_posix(),
            passed=False,
            mutation=None,
            detail="no deterministic fault could be planted in oracle",
        )
    mutated_text, mutation_desc = mutated
    source_dir = (
        resolved_root if resolved_oracle.is_relative_to(resolved_root) else resolved_oracle.parent
    )
    rel_oracle = resolved_oracle.relative_to(source_dir)
    with tempfile.TemporaryDirectory(prefix="ratchet-oracle-") as tmp_dir:
        temp_root = Path(tmp_dir) / "workspace"
        shutil.copytree(source_dir, temp_root, ignore=_ignore_copy, symlinks=True)
        temp_oracle = temp_root / rel_oracle
        rewritten = [
            arg.replace(str(resolved_oracle), str(temp_oracle)).replace(
                str(source_dir), str(temp_root)
            )
            for arg in cmd
        ]
        clean_env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
        clean_run = subprocess.run(
            rewritten, cwd=temp_root, env=clean_env, capture_output=True, text=True, check=False
        )
        if clean_run.returncode != 0:
            return VerifyOracleResult(
                oracle=oracle_path.as_posix(),
                passed=False,
                mutation=mutation_desc,
                detail="verification command failed on clean oracle before mutation",
            )
        temp_oracle.write_text(mutated_text, encoding="utf-8")
        mutated_run = subprocess.run(
            rewritten,
            cwd=temp_root,
            env={**clean_env, "RATCHET_ORACLE_MUTATED": "1"},
            capture_output=True,
            text=True,
            check=False,
        )
        if mutated_run.returncode == 0:
            return VerifyOracleResult(
                oracle=oracle_path.as_posix(),
                passed=False,
                mutation=mutation_desc,
                detail=f"test suite stayed green after planting fault ({mutation_desc}) in oracle",
            )
        return VerifyOracleResult(
            oracle=oracle_path.as_posix(),
            passed=True,
            mutation=mutation_desc,
            detail=f"test suite caught planted fault ({mutation_desc}) in oracle",
        )


def _format_finding(finding: Finding) -> str:
    loc = f"{finding.path}:{finding.line}" if finding.line > 0 else finding.path
    return f"{loc}: [{finding.kind}] {finding.test_name}: {finding.detail}"


def _cmd_check(options: argparse.Namespace) -> int:
    root = options.root.resolve() if options.root is not None else None
    paths = [Path(item) for item in options.paths]
    findings, gt_skipped = check_paths(
        paths,
        root=root,
        allow_skip_reasons=options.allow_skip_reason or (),
        base=options.base,
    )
    if options.json:
        payload = {
            "passed": not findings,
            "ground_truth_preserved": gt_skipped,
            "findings": [finding.to_dict() for finding in findings],
        }
        print(json.dumps(payload))
    elif not findings:
        print("anti-tautology: green")
    else:
        for finding in findings:
            print(_format_finding(finding))
    return 1 if findings else 0


def _cmd_oracle_independence(options: argparse.Namespace) -> int:
    result = oracle_independence(
        Path(options.oracle),
        Path(options.impl),
        max_similarity=options.max_similarity,
        shingle_size=options.shingle_size,
    )
    if options.json:
        print(json.dumps(result.to_dict()))
    elif result.error is not None:
        print(f"oracle-independence: red: {result.error}")
    elif result.passed:
        print(
            f"oracle-independence: green: similarity {result.similarity:.4f}"
            f" <= {result.max_similarity:.4f} ({result.mode})"
        )
    else:
        print(
            f"oracle-independence: red: similarity {result.similarity:.4f}"
            f" > {result.max_similarity:.4f} ({result.mode});"
            " oracle duplicates implementation under test"
        )
    return 0 if result.passed else 1


def _cmd_verify_oracle(options: argparse.Namespace) -> int:
    result = verify_oracle(Path(options.oracle), list(options.cmd or []), root=options.root)
    if options.json:
        print(json.dumps(result.to_dict()))
    else:
        verdict = "green" if result.passed else "red"
        print(f"verify-oracle: {verdict}: {result.detail}")
    return 0 if result.passed else 1


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="anti_tautology.py")
    sub = parser.add_subparsers(dest="subcommand", required=True)

    p_check = sub.add_parser("check")
    p_check.add_argument("paths", nargs="+")
    p_check.add_argument("--root", type=Path)
    p_check.add_argument("--base")
    p_check.add_argument("--allow-skip-reason", action="append")
    p_check.add_argument("--json", action="store_true")

    p_indep = sub.add_parser("oracle-independence")
    p_indep.add_argument("--oracle", required=True)
    p_indep.add_argument("--impl", required=True)
    p_indep.add_argument("--max-similarity", type=float, default=DEFAULT_MAX_SIMILARITY)
    p_indep.add_argument("--shingle-size", type=int, default=DEFAULT_SHINGLE_SIZE)
    p_indep.add_argument("--json", action="store_true")

    p_verify = sub.add_parser("verify-oracle")
    p_verify.add_argument("--oracle", required=True)
    p_verify.add_argument("--root", type=Path, default=Path())
    p_verify.add_argument("--json", action="store_true")
    p_verify.add_argument("--cmd", nargs=argparse.REMAINDER, required=True)

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    options = parser.parse_args(argv[1:] if argv is not None else None)
    if options.subcommand == "check":
        return _cmd_check(options)
    if options.subcommand == "oracle-independence":
        return _cmd_oracle_independence(options)
    return _cmd_verify_oracle(options)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
