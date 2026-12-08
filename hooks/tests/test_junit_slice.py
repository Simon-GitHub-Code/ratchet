from __future__ import annotations

import runpy
import sys
from pathlib import Path

import pytest

import junit_slice


def test_junit_slice_passes_and_filters_by_match(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    report = tmp_path / "junit.xml"
    report.write_text(
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        "<testsuites>\n"
        '  <testsuite name="suite">\n'
        '    <testcase file="tests/safeguards/test_auth.py"'
        ' classname="tests.safeguards.test_auth" name="test_denies"/>\n'
        '    <testcase classname="tests.unit.test_math" name="test_add"/>\n'
        "  </testsuite>\n"
        "</testsuites>\n",
        encoding="utf-8",
    )
    args = ["--report", str(report), "--match", "tests/safeguards/test_auth.py"]
    assert junit_slice.main(args) == 0
    assert "junit-slice: green: 1 test(s) passed" in capsys.readouterr().out
    assert junit_slice.main(["--report", str(report)]) == 0
    assert "junit-slice: green: 2 test(s) passed" in capsys.readouterr().out


def test_junit_slice_reports_failures_errors_skipped_missing_and_invalid(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    missing = tmp_path / "missing.xml"
    assert junit_slice.main(["--report", str(missing)]) == 1
    assert "missing report" in capsys.readouterr().err

    broken = tmp_path / "broken.xml"
    broken.write_text("<testsuites>", encoding="utf-8")
    assert junit_slice.main(["--report", str(broken)]) == 1
    assert "invalid XML" in capsys.readouterr().err

    empty_match = tmp_path / "empty.xml"
    empty_match.write_text('<testcase classname="pkg.a" name="ok"/>\n', encoding="utf-8")
    assert junit_slice.main(["--report", str(empty_match), "--match", "pkg.other"]) == 1
    assert "0 tests matched (pkg.other)" in capsys.readouterr().err
    assert junit_slice.main(["--report", str(empty_match), "--match", "pkg.a"]) == 0
    capsys.readouterr()

    no_cases = tmp_path / "nocases.xml"
    no_cases.write_text("<testsuites/>\n", encoding="utf-8")
    assert junit_slice.main(["--report", str(no_cases)]) == 1
    assert "0 tests matched (*)" in capsys.readouterr().err

    mixed = tmp_path / "mixed.xml"
    mixed.write_text(
        "<testsuite>\n"
        '  <testcase classname="s.a" name="fail_msg"><failure message="boom"/></testcase>\n'
        '  <testcase classname="s.a" name="err_plain"><error/></testcase>\n'
        '  <testcase classname="s.a" name="skip_one"><skipped/></testcase>\n'
        '  <testcase classname="s.a" name="pass_one"><system-out>ok</system-out></testcase>\n'
        "</testsuite>\n",
        encoding="utf-8",
    )
    assert junit_slice.main(["--report", str(mixed), "--match", "s.a"]) == 1
    err = capsys.readouterr().err
    assert "fail_msg: boom" in err
    assert "err_plain" in err
    assert "skip_one: skipped" in err

    skip_only = tmp_path / "skip.xml"
    skip_only.write_text(
        '<testsuite><testcase classname="s.b" name="skip_ok"><skipped/></testcase></testsuite>\n',
        encoding="utf-8",
    )
    assert junit_slice.main(["--report", str(skip_only), "--match", "s.b", "--allow-skipped"]) == 0
    assert "0 test(s) passed" in capsys.readouterr().out


def test_junit_slice_script_entrypoint(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    report = tmp_path / "one.xml"
    xml = '<testsuite><testcase classname="m" name="t"/></testsuite>\n'
    report.write_text(xml, encoding="utf-8")
    monkeypatch.setattr(sys, "argv", ["junit_slice.py", "--report", str(report)])
    with pytest.raises(SystemExit) as exc:
        runpy.run_path(str(Path(junit_slice.__file__).resolve()), run_name="__main__")
    assert exc.value.code == 0
    assert "1 test(s) passed" in capsys.readouterr().out
