from __future__ import annotations

import json
import sys
from typing import TYPE_CHECKING

import pytest

import anti_tautology as at
from tests.repos import branch, repository, write

if TYPE_CHECKING:
    from pathlib import Path

Out = pytest.CaptureFixture[str]


def test_python_clean_tests_have_zero_findings() -> None:
    source = (
        "def helper():\n"
        "    return 1\n\n"
        "def test_value():\n"
        "    result = helper()\n"
        "    assert result == 1\n\n"
        "async def test_async_value():\n"
        "    result = helper()\n"
        "    assert result != 2\n\n"
        "def test_raises_guard(ctx):\n"
        "    with ctx.raises(ValueError):\n"
        "        raise ValueError('boom')\n\n"
        "def test_mock_and_observable(mock_sink):\n"
        "    value = helper()\n"
        "    assert value == 1\n"
        "    mock_sink.assert_called_once()\n\n"
        "def test_early_return_after_assert():\n"
        "    value = helper()\n"
        "    assert value == 1\n"
        "    return\n\n"
        "def test_conditional_return(flag):\n"
        "    if flag:\n"
        "        return\n"
        "    assert helper() == 1\n\n"
        "def test_assert_false_is_deliberate():\n"
        "    assert False\n\n"
        "def test_lambda_call():\n"
        "    (lambda: None)()\n"
        "    assert helper() == 1\n\n"
        "def test_or_non_tautology(a, b):\n"
        "    assert a or b\n\n"
        "class TestSuite:\n"
        "    def helper_method(self):\n"
        "        return 2\n"
        "    def test_method_ok(self):\n"
        "        self.assertEqual(self.helper_method(), 2)\n"
        "        self.assertTrue(self.helper_method() > 0)\n"
        "        self.assertFalse(self.helper_method() < 0)\n"
    )
    assert at.check_python_text("tests/test_clean.py", source) == []


def test_python_detects_all_four_tautology_classes() -> None:
    source = (
        "def test_zero():\n"
        "    x = 1 + 2\n"
        "    y = x * 3\n\n"
        "def test_self_cmp(x):\n"
        "    assert f(x) == f(x)\n"
        "    assert x == x\n"
        "    assert True\n"
        "    assert 1 == 1\n"
        "    assert not False\n"
        "    assert not (not True)\n"
        "    assert x or True\n"
        "    assert x or not x\n\n"
        "def test_early_return():\n"
        "    x = 1\n"
        "    return\n"
        "    assert x == 1\n\n"
        "def test_if_true_early_return():\n"
        "    if True:\n"
        "        return\n"
        "    assert 1 == 2\n\n"
        "def test_if_true_no_return():\n"
        "    if True:\n"
        "        x = 1\n"
        "    assert x == 2\n\n"
        "def test_mock_only_call(m):\n"
        "    m.assert_called_once_with(1)\n\n"
        "def test_mock_only_attr(m):\n"
        "    assert m.called\n"
        "    assert m.call_count == 1\n\n"
        "def test_mock_attr_plus_real_var(m, result):\n"
        "    assert m.called and result == 1\n\n"
        "def test_mock_attr_with_call(m, fn):\n"
        "    assert m.call_count == fn()\n\n"
        "class TestMethodTautologies:\n"
        "    def test_eq_tautologies(self, x):\n"
        "        self.assertEqual(x, x)\n"
        "        self.assertTrue(True)\n"
        "        self.assertFalse(False)\n"
    )
    findings = at.check_python_text("tests/test_bad.py", source)
    by_test: dict[str, list[str]] = {}
    for item in findings:
        by_test.setdefault(item.test_name, []).append(item.kind)

    assert by_test["test_zero"] == [at.ZERO_ASSERTION]
    assert by_test["test_self_cmp"] == [at.SELF_COMPARISON] * 8
    assert by_test["test_early_return"] == [at.EARLY_RETURN_SKIP]
    assert by_test["test_if_true_early_return"] == [at.EARLY_RETURN_SKIP]
    assert "test_if_true_no_return" not in by_test
    assert by_test["test_mock_only_call"] == [at.MOCK_ONLY]
    assert by_test["test_mock_only_attr"] == [at.MOCK_ONLY]
    assert "test_mock_attr_plus_real_var" not in by_test
    assert "test_mock_attr_with_call" not in by_test
    assert by_test["test_eq_tautologies"] == [at.SELF_COMPARISON] * 3


def test_python_skip_decorators_calls_and_allowlists() -> None:
    source = (
        "@skip\n"
        "def test_bare_skip():\n"
        "    assert 1 == 2\n\n"
        "@mark.skip()\n"
        "def test_unreasoned_skip():\n"
        "    assert 1 == 2\n\n"
        "@mark.skip(other=1)\n"
        "def test_non_reason_kw_skip():\n"
        "    assert 1 == 2\n\n"
        "@mark.skip(reason='flaky')\n"
        "def test_vague_skip():\n"
        "    assert 1 == 2\n\n"
        "@mark.skip(reason='tracked in #412')\n"
        "def test_ticket_skip():\n"
        "    assert 1 == 2\n\n"
        "@mark.skip('OFFLINE-ONLY')\n"
        "def test_allowlisted_skip():\n"
        "    assert 1 == 2\n\n"
        "@mark.skipIf(True, 'no ticket')\n"
        "def test_skip_if_true():\n"
        "    assert 1 == 2\n\n"
        "@mark.skipIf(False, 'never runs')\n"
        "def test_skip_if_false():\n"
        "    assert 1 == 2\n\n"
        "@mark.skipIf(True, 'PROJ-99')\n"
        "def test_skip_if_ticket():\n"
        "    assert 1 == 2\n\n"
        "@other_decorator\n"
        "def test_other_dec():\n"
        "    assert 1 == 2\n\n"
        "def test_body_skip_bad(runner):\n"
        "    runner.skip('later')\n"
        "    assert 1 == 2\n\n"
        "def test_body_skip_ok(runner):\n"
        "    runner.skip('owner:alice')\n"
        "    assert 1 == 2\n\n"
        "def test_body_skip_non_const(runner, msg):\n"
        "    runner.skip(msg)\n\n"
        "def test_return_after_mock(m):\n"
        "    m.assert_called_once()\n"
        "    return\n"
    )
    findings = at.check_python_text(
        "tests/test_skips.py", source, allow_skip_reasons=("OFFLINE-ONLY", "")
    )
    flagged = {(f.test_name, f.kind) for f in findings}
    assert ("test_bare_skip", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_unreasoned_skip", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_non_reason_kw_skip", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_vague_skip", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_skip_if_true", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_body_skip_bad", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_body_skip_non_const", at.EARLY_RETURN_SKIP) in flagged
    assert ("test_return_after_mock", at.MOCK_ONLY) in flagged
    for clean_name in (
        "test_ticket_skip",
        "test_allowlisted_skip",
        "test_skip_if_false",
        "test_skip_if_ticket",
        "test_other_dec",
        "test_body_skip_ok",
    ):
        assert all(f.test_name != clean_name for f in findings)


def test_python_syntax_error_is_reported() -> None:
    findings = at.check_python_text("tests/broken.py", "def test_bad(:\n")
    assert len(findings) == 1
    assert findings[0].kind == at.PARSE_ERROR


def test_brace_delimited_clean_and_tautological_tests() -> None:
    source = """
// comment with assert(true) and test("fake", () => {})
/* multi-line
   comment with return; */
fn helper_not_a_test() {
    let x = 1;
}
test("clean arrow", () => {
    const label = "escaped \\" quote { }";
    const value = compute(label);
    expect(value).toBe(42);
});
it("clean function", function() {
    if (cond) {
        return;
    }
    assert(result != 0);
});
#[test]
#[should_panic]
fn panics_on_bad_input() {
    bad();
}
#[test]
#[ignore]
fn ignored_without_ticket() {
    assert_eq!(a, b);
}
test.skip("skipped with #123", () => {
    expect(a).toBe(b);
});
test.skip("skipped without ticket", () => {
    expect(a).toBe(b);
});
test("vacuous", () => {
    const x = 1 + 2;
});
test("self cmp", () => {
    expect(f(x)).toEqual(f(x));
    assert_eq!(v, v);
    assert(true);
});
test("early return", () => {
    const x = 1;
    return;
    expect(x).toBe(2);
});
test("mock only", () => {
    expect(spy).toHaveBeenCalledTimes(1);
});
func TestGoSkip(t *testing.T) {
    t.Skip("wip")
    t.Skip("tracked #77")
}
test("unclosed", () => {
    const x = "unterminated
"""
    findings = at.check_brace_text("tests/sample.ts", source)
    by_test: dict[str, list[str]] = {}
    for item in findings:
        by_test.setdefault(item.test_name, []).append(item.kind)

    assert "clean arrow" not in by_test
    assert "clean function" not in by_test
    assert "panics_on_bad_input" not in by_test
    assert "skipped with #123" not in by_test
    assert "helper_not_a_test" not in by_test
    assert by_test["ignored_without_ticket"] == [at.EARLY_RETURN_SKIP]
    assert by_test["skipped without ticket"] == [at.EARLY_RETURN_SKIP]
    assert by_test["vacuous"] == [at.ZERO_ASSERTION]
    assert by_test["self cmp"] == [at.SELF_COMPARISON] * 3
    assert by_test["early return"] == [at.EARLY_RETURN_SKIP]
    assert by_test["mock only"] == [at.MOCK_ONLY]
    assert by_test["TestGoSkip"] == [at.EARLY_RETURN_SKIP]
    assert by_test["unclosed"] == [at.ZERO_ASSERTION]


def test_check_paths_ground_truth_preservation_and_git_immutability(
    tmp_path: Path, capsys: Out
) -> None:
    repo = repository(
        tmp_path,
        {
            "tests/test_ok.py": "def test_ok():\n    assert 1 + 1 == 2\n",
            "tests/sub/sample.ts": 'test("ok", () => {\n  expect(a).toBe(1);\n});\n',
            "tests/ground-truth/expected.py": "EXPECTED = {'a': 1}\n",
            "tests/ground-truth/data.json": '{"ok": true}\n',
            "tests/notes.txt": "not a test\n",
            "tests/__pycache__/ignored.py": "def test_zero():\n    pass\n",
        },
    )
    (repo / "tests/binary.py").write_bytes(b"\xff\xfe\x00")
    branch(repo)
    write(repo, "tests/ground-truth/new_fixture.json", '{"v": 2}\n')

    assert (
        at.main(
            [
                "anti_tautology.py",
                "check",
                str(repo / "tests"),
                str(repo / "tests/ground-truth/expected.py"),
                str(repo / "tests/notes.txt"),
                str(repo / "tests/missing.py"),
                "--root",
                str(repo),
                "--base",
                "main",
                "--json",
            ]
        )
        == 0
    )
    payload = json.loads(capsys.readouterr().out)
    assert payload["passed"] is True
    assert payload["ground_truth_preserved"] == 4
    assert payload["findings"] == []

    assert at.main(["anti_tautology.py", "check", str(repo / "tests/test_ok.py")]) == 0
    assert capsys.readouterr().out == "anti-tautology: green\n"

    write(repo, "tests/ground-truth/data.json", '{"ok": false}\n')
    write(repo, "tests/test_ok.py", "def test_ok():\n    assert 2 + 2 == 4\n")
    assert (
        at.main(
            [
                "anti_tautology.py",
                "check",
                str(repo / "tests/test_ok.py"),
                "--root",
                str(repo),
                "--base",
                "main",
                "--json",
            ]
        )
        == 1
    )
    red_json = json.loads(capsys.readouterr().out)
    assert red_json["passed"] is False
    assert red_json["findings"][0]["kind"] == at.GROUND_TRUTH_MUTATED

    assert (
        at.main(
            [
                "anti_tautology.py",
                "check",
                str(repo / "tests/test_ok.py"),
                "--root",
                str(repo),
                "--base",
                "main",
            ]
        )
        == 1
    )
    out = capsys.readouterr().out
    assert "ground-truth-mutated" in out
    assert "tests/ground-truth/data.json" in out


def test_oracle_independence_ast_generic_and_errors(tmp_path: Path, capsys: Out) -> None:
    impl_py = tmp_path / "impl.py"
    oracle_copy = tmp_path / "oracle_copy.py"
    oracle_indep = tmp_path / "oracle_indep.py"
    impl_py.write_text(
        '"""doc"""\n'
        "import math\n"
        "def f(nums):\n"
        "    total = 0\n"
        "    flag = True\n"
        "    label = 'x'\n"
        "    empty = None\n"
        "    for n in nums:\n"
        "        if n > 0:\n"
        "            total += n\n"
        "    return total\n",
        encoding="utf-8",
    )
    oracle_copy.write_text(
        "def ref(values):\n"
        "    acc = 0\n"
        "    ok = False\n"
        "    tag = 'y'\n"
        "    nothing = None\n"
        "    for v in values:\n"
        "        if v > 0:\n"
        "            acc += v\n"
        "    return acc\n",
        encoding="utf-8",
    )
    oracle_indep.write_text(
        "def ref(values):\n    return sum(v for v in values if v > 0)\n",
        encoding="utf-8",
    )

    assert (
        at.main(
            [
                "anti_tautology.py",
                "oracle-independence",
                "--oracle",
                str(oracle_copy),
                "--impl",
                str(impl_py),
            ]
        )
        == 1
    )
    assert "oracle-independence: red:" in capsys.readouterr().out

    assert (
        at.main(
            [
                "anti_tautology.py",
                "oracle-independence",
                "--oracle",
                str(oracle_indep),
                "--impl",
                str(impl_py),
                "--json",
            ]
        )
        == 0
    )
    indep_payload = json.loads(capsys.readouterr().out)
    assert indep_payload["passed"] is True
    assert indep_payload["mode"] == "ast"

    assert (
        at.main(
            [
                "anti_tautology.py",
                "oracle-independence",
                "--oracle",
                str(oracle_indep),
                "--impl",
                str(impl_py),
            ]
        )
        == 0
    )
    assert "oracle-independence: green:" in capsys.readouterr().out

    bad_py = tmp_path / "bad.py"
    bad_py.write_text("def broken(:\n    return 1\n", encoding="utf-8")
    res_fallback = at.oracle_independence(bad_py, impl_py)
    assert res_fallback.mode == "tokens"

    ts_a = tmp_path / "a.ts"
    ts_b = tmp_path / "b.ts"
    ts_a.write_text(
        "// comment\nfunction add(a, b) {\n  const msg = 'hi';\n  return a + b + 1;\n}\n",
        encoding="utf-8",
    )
    ts_b.write_text(
        "function sum(x, y) {\n  const txt = 'yo';\n  return x + y + 2;\n}\n",
        encoding="utf-8",
    )
    ts_res = at.oracle_independence(ts_a, ts_b)
    assert ts_res.mode == "tokens"
    assert ts_res.passed is False

    short_a = tmp_path / "short_a.ts"
    short_b = tmp_path / "short_b.ts"
    short_a.write_text("return 1", encoding="utf-8")
    short_b.write_text("return 2", encoding="utf-8")
    assert at.oracle_independence(short_a, short_b, shingle_size=10).similarity == 1.0

    empty_a = tmp_path / "empty_a.ts"
    empty_b = tmp_path / "empty_b.ts"
    empty_a.write_text("", encoding="utf-8")
    empty_b.write_text("", encoding="utf-8")
    assert at.oracle_independence(empty_a, empty_b).similarity == 0.0

    assert (
        at.main(
            [
                "anti_tautology.py",
                "oracle-independence",
                "--oracle",
                str(tmp_path / "missing.py"),
                "--impl",
                str(impl_py),
            ]
        )
        == 1
    )
    assert "unreadable or missing" in capsys.readouterr().out


def test_verify_oracle_mutators_isolation_and_cli(tmp_path: Path, capsys: Out) -> None:
    workspace = tmp_path / "ws"
    workspace.mkdir()
    (workspace / ".git").mkdir()
    (workspace / ".git/HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
    oracle = workspace / "oracle.py"
    original_oracle = "def check(x):\n    assert x > 0\n"
    oracle.write_text(original_oracle, encoding="utf-8")
    runner = workspace / "run.py"
    runner.write_text("import oracle; oracle.check(5)\n", encoding="utf-8")

    assert (
        at.main(
            [
                "anti_tautology.py",
                "verify-oracle",
                "--root",
                str(workspace),
                "--oracle",
                str(oracle),
                "--cmd",
                sys.executable,
                str(runner),
            ]
        )
        == 0
    )
    assert "verify-oracle: green:" in capsys.readouterr().out
    assert oracle.read_text(encoding="utf-8") == original_oracle

    weak_runner = workspace / "weak.py"
    weak_runner.write_text("pass\n", encoding="utf-8")
    assert (
        at.main(
            [
                "anti_tautology.py",
                "verify-oracle",
                "--root",
                str(workspace),
                "--oracle",
                str(oracle),
                "--json",
                "--cmd",
                sys.executable,
                str(weak_runner),
            ]
        )
        == 1
    )
    weak_payload = json.loads(capsys.readouterr().out)
    assert weak_payload["passed"] is False
    assert "stayed green" in weak_payload["detail"]

    failing_runner = workspace / "fail.py"
    failing_runner.write_text("raise SystemExit(1)\n", encoding="utf-8")
    assert (
        at.main(
            [
                "anti_tautology.py",
                "verify-oracle",
                "--root",
                str(workspace),
                "--oracle",
                str(oracle),
                "--cmd",
                sys.executable,
                str(failing_runner),
            ]
        )
        == 1
    )
    assert "failed on clean oracle" in capsys.readouterr().out

    outside = tmp_path / "outside"
    outside.mkdir()
    ext_oracle = outside / "ext.py"
    ext_oracle.write_text("def ref(a, b):\n    return a + b\n", encoding="utf-8")
    ext_runner = outside / "check_ext.py"
    ext_runner.write_text("import ext; assert ext.ref(2, 3) == 5\n", encoding="utf-8")
    res_ext = at.verify_oracle(ext_oracle, [sys.executable, str(ext_runner)], root=workspace)
    assert res_ext.passed is True

    assert at.verify_oracle(tmp_path / "nope.py", ["true"], root=workspace).passed is False
    assert at.verify_oracle(oracle, [], root=workspace).passed is False

    unplantable = workspace / "empty.py"
    unplantable.write_text("x = 1\n", encoding="utf-8")
    assert (
        at.verify_oracle(unplantable, [sys.executable, "-c", "pass"], root=workspace).passed
        is False
    )


@pytest.mark.parametrize(
    ("suffix", "source", "expected_fragment"),
    [
        (".py", "def f(x):\n    assert x == 1\n", "invert assert condition"),
        (".py", "def f(x):\n    return x == 1\n", "flip comparison == -> !="),
        (".py", "def f(x):\n    return x in [1, 2]\n", "replace return value with None"),
        (".py", "def f():\n    return True\n", "flip bool -> False"),
        (".py", "def f():\n    return False\n", "flip bool -> True"),
        (".py", "def f(a, b):\n    return a + b\n", "swap operator + -> -"),
        (".py", "def f(a, b):\n    return a / b\n", "replace return value with None"),
        (".py", "def f(x):\n    return x\n", "replace return value with None"),
        (".py", "def f():\n    return\n", None),
        (".py", "def broken(:\n    a == b\n", "== -> !="),
        (".ts", "function f(a, b) { return a === b; }\n", "=== -> !=="),
        (".ts", "const x = 1;\n", None),
    ],
)
def test_oracle_source_mutator_strategies(
    tmp_path: Path, *, suffix: str, source: str, expected_fragment: str | None
) -> None:
    target = tmp_path / f"oracle{suffix}"
    result = at._mutate_oracle_source(target, source)  # noqa: SLF001 # -- tests each mutator strategy
    if expected_fragment is None:
        assert result is None
    else:
        assert result is not None
        mutated, desc = result
        assert mutated != source
        assert expected_fragment in desc
        if suffix == ".py" and "broken" not in source:
            compile(mutated, str(target), "exec")
