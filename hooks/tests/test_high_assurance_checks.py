from __future__ import annotations

import json
import sys
from typing import TYPE_CHECKING

import high_assurance_checks as hac

if TYPE_CHECKING:
    from pathlib import Path

    import pytest


def test_error_envelope_checks_clean_missing_and_leaks(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert hac.main(["check-error-envelope"]) == 1
    assert "no error envelope samples provided" in capsys.readouterr().err

    missing = tmp_path / "missing.json"
    assert hac.main(["check-error-envelope", "--sample", str(missing)]) == 1
    assert "missing sample file" in capsys.readouterr().err

    clean = tmp_path / "clean.json"
    clean.write_text(
        '{"error": "bad_request", "code": 400, "request_id": "req-1"}\n', encoding="utf-8"
    )
    assert hac.main(["check-error-envelope", "--sample", str(clean)]) == 0
    assert "checked 1 error envelope sample(s) with 0 leaks" in capsys.readouterr().out

    leaky = tmp_path / "leaky.json"
    leaky.write_text(
        '{"error": "Traceback (most recent call last):\\n'
        '  File \\"/home/app/server.py\\", line 12\\n'
        '  Authorization: Bearer supersecrettoken12345"}\n',
        encoding="utf-8",
    )
    assert hac.main(["check-error-envelope", "--sample", str(leaky)]) == 1
    err = capsys.readouterr().err
    assert "stack-trace" in err
    assert "internal-path" in err
    assert "credential-pattern" in err


def test_wire_compat_schema_validation_and_semver(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    base = tmp_path / "base.json"
    head = tmp_path / "head.json"
    assert (
        hac.main(["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]) == 1
    )
    assert "missing file" in capsys.readouterr().err

    base.write_text("{bad json", encoding="utf-8")
    head.write_text("[]", encoding="utf-8")
    assert (
        hac.main(["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]) == 1
    )
    err = capsys.readouterr().err
    assert "invalid JSON" in err
    assert "must be an object" in err

    base.write_text(json.dumps({"version": "bad", "fields": "not-a-dict"}), encoding="utf-8")
    head.write_text(json.dumps({"version": 123, "fields": {"a": 42}}), encoding="utf-8")
    assert (
        hac.main(["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]) == 1
    )
    err = capsys.readouterr().err
    assert "must define a 'fields' object" in err
    assert "must be a type string" in err
    assert "invalid or missing SemVer" in err

    base_doc = {
        "version": "1.0.0",
        "fields": {
            "id": {"type": "string", "required": True},
            "count": {"type": "integer", "required": False},
            "note": "string",
            "tag": "custom",
        },
    }
    head_compat = {
        "version": "1.1.0",
        "fields": {
            "id": {"type": "string", "required": False},
            "count": {"type": "integer", "required": False},
            "note": "string",
            "tag": "custom",
            "extra": {"type": "boolean", "required": False},
        },
    }
    base.write_text(json.dumps(base_doc), encoding="utf-8")
    head.write_text(json.dumps(head_compat), encoding="utf-8")
    assert (
        hac.main(["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]) == 0
    )
    assert "wire schema and N-1 forward compatibility hold" in capsys.readouterr().out

    head_breaking = {
        "version": "1.2.0",
        "fields": {
            "id": {"type": "integer", "required": True},
            "count": {"type": "integer", "required": True},
            "tag": "custom",
            "new_req": {"type": "string", "required": True},
        },
    }
    head.write_text(json.dumps(head_breaking), encoding="utf-8")
    assert (
        hac.main(["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]) == 1
    )
    err = capsys.readouterr().err
    assert "breaking wire change without major version bump" in err
    assert "removed field 'note'" in err
    assert "changed type of field 'id'" in err
    assert "tightened field 'count'" in err
    assert "added required field 'new_req'" in err

    assert (
        hac.main(
            [
                "check-wire-compat",
                "--base-schema",
                str(base),
                "--head-schema",
                str(head),
                "--base-version",
                "1.0.0",
                "--head-version",
                "2.0.0",
            ]
        )
        == 0
    )
    capsys.readouterr()


def test_wire_compat_forward_reader_checks(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    base_doc = {
        "version": "1.0.0",
        "fields": {"id": {"type": "string", "required": True}, "tag": "custom"},
    }
    head_doc = {
        "version": "1.1.0",
        "fields": {
            "id": {"type": "string", "required": True},
            "tag": "custom",
            "extra": {"type": "boolean", "required": False},
        },
    }
    base = tmp_path / "base.json"
    head = tmp_path / "head.json"
    base.write_text(json.dumps({**base_doc, "additionalProperties": False}), encoding="utf-8")
    head.write_text(json.dumps(head_doc), encoding="utf-8")
    assert (
        hac.main(["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]) == 1
    )
    assert "N-1 base schema rejects additive unknown fields" in capsys.readouterr().err

    base.write_text(json.dumps(base_doc), encoding="utf-8")
    ok_reader = f"{sys.executable} -c 'import json, sys; json.load(sys.stdin)'"
    common = ["check-wire-compat", "--base-schema", str(base), "--head-schema", str(head)]
    assert hac.main([*common, "--reader-cmd", ok_reader]) == 0
    capsys.readouterr()

    payload = tmp_path / "payload.json"
    payload.write_text('{"id": "1"}\n', encoding="utf-8")
    assert hac.main([*common, "--reader-cmd", ok_reader, "--payload", str(payload)]) == 0
    capsys.readouterr()

    missing_payload = tmp_path / "missing-payload.json"
    assert hac.main([*common, "--reader-cmd", ok_reader, "--payload", str(missing_payload)]) == 1
    assert "missing file" in capsys.readouterr().err

    assert hac.main([*common, "--reader-cmd", "   "]) == 1
    assert "empty command" in capsys.readouterr().err

    strict_reader = (
        f"{sys.executable} -c "
        "'import json, sys; d = json.load(sys.stdin); "
        'sys.exit("unknown field" if "__ratchet_forward_compat_probe__" in d else 0)\''
    )
    assert hac.main([*common, "--reader-cmd", strict_reader]) == 1
    assert "N-1 reader rejected additive unknown field" in capsys.readouterr().err

    silent_fail_reader = f"{sys.executable} -c 'import sys; sys.exit(1)'"
    assert hac.main([*common, "--reader-cmd", silent_fail_reader]) == 1
    assert "N-1 reader rejected additive unknown field" in capsys.readouterr().err


def test_ssrf_target_policy_accepts_public_and_refuses_internal(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert hac.main(["check-ssrf-target"]) == 1
    assert "no outbound targets provided" in capsys.readouterr().err

    assert hac.main(["check-ssrf-target", "--targets-file", str(tmp_path / "missing.txt")]) == 1
    assert "missing targets file" in capsys.readouterr().err

    good_file = tmp_path / "targets.txt"
    good_file.write_text(
        "\nhttps://api.example.com/v1/items\n93.184.216.34\n[2606:2800:220:1:248:1893:25c8:1946]\n",
        encoding="utf-8",
    )
    assert hac.main(["check-ssrf-target", "--targets-file", str(good_file)]) == 0
    assert "verified 3 outbound target(s)" in capsys.readouterr().out

    assert hac.ssrf_target_problem("   ") == "empty target"
    assert hac.ssrf_target_problem("file:///etc/passwd") == "disallowed scheme 'file'"
    assert hac.ssrf_target_problem("http:///no-host") == "missing hostname"
    assert (
        hac.ssrf_target_problem("http://localhost:8080") == "blocked internal hostname 'localhost'"
    )
    assert (
        hac.ssrf_target_problem("http://metadata.google.internal/")
        == "blocked internal hostname 'metadata.google.internal'"
    )
    assert (
        hac.ssrf_target_problem("https://db.internal/query")
        == "blocked internal hostname 'db.internal'"
    )
    assert hac.ssrf_target_problem("http://127.0.0.1/admin") == "loopback address"
    assert hac.ssrf_target_problem("http://[::1]/admin") == "loopback address"
    assert hac.ssrf_target_problem("http://169.254.169.254/latest") == "link-local/metadata address"
    assert hac.ssrf_target_problem("http://10.0.0.5/internal") == "private address"
    assert hac.ssrf_target_problem("http://[fc00::1]/") == "private address"
    assert hac.ssrf_target_problem("http://[::ffff:169.254.169.254]/") == (
        "ipv4-mapped link-local/metadata address"
    )
    assert hac.ssrf_target_problem("http://[::ffff:93.184.216.34]/") is None
    assert hac.ssrf_target_problem("http://2130706433/") == "loopback address"
    assert hac.ssrf_target_problem("http://100.64.0.1/") == "non-global address"
    assert hac.ssrf_target_problem("https://99999999999999/") is None

    assert (
        hac.main(["check-ssrf-target", "--target", "http://169.254.169.254/latest/meta-data/"]) == 1
    )
    assert "SSRF target refused" in capsys.readouterr().err


def test_bundle_budget_cli_rules(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert hac.main(["check-bundle-budget", "--root", str(tmp_path)]) == 1
    assert "no bundle budget rules configured" in capsys.readouterr().err

    assert hac.parse_budget_spec("no-equals") is None
    assert hac.parse_budget_spec("=100") is None
    assert hac.parse_budget_spec("dist/*.bundle=abc") is None
    assert hac.parse_budget_spec("dist/*.bundle=0") is None
    assert hac.parse_budget_spec("dist/*.bundle=250") == ("dist/*.bundle", 250)

    assert hac.main(["check-bundle-budget", "--root", str(tmp_path), "--budget", "invalid"]) == 1
    assert "invalid --budget" in capsys.readouterr().err

    dist = tmp_path / "dist"
    (dist / "subdir.bundle").mkdir(parents=True)
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--budget", "dist/*.bundle=200"])
        == 1
    )
    assert "matched 0 files" in capsys.readouterr().err

    (dist / "app.bundle").write_bytes(b"a" * 120)
    (dist / "vendor.bundle").write_bytes(b"b" * 70)
    assert (
        hac.main(
            [
                "check-bundle-budget",
                "--root",
                str(tmp_path),
                "--budget",
                "dist/*.bundle=200",
                "--total-max",
                "200",
            ]
        )
        == 0
    )
    assert "bundles within budget (190 bytes total)" in capsys.readouterr().out

    assert (
        hac.main(
            [
                "check-bundle-budget",
                "--root",
                str(tmp_path),
                "--budget",
                "dist/*.bundle=150",
                "--total-max",
                "180",
            ]
        )
        == 1
    )
    err = capsys.readouterr().err
    assert "bundle budget exceeded for 'dist/*.bundle': 190 bytes > 150 bytes" in err
    assert "total bundle budget exceeded: 190 bytes > 180 bytes" in err


def test_bundle_budget_toml_config(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    dist = tmp_path / "dist"
    dist.mkdir()
    (dist / "app.bundle").write_bytes(b"a" * 120)
    (dist / "vendor.bundle").write_bytes(b"b" * 70)

    missing_cfg = tmp_path / "missing.toml"
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--config", str(missing_cfg)])
        == 1
    )
    assert "missing budget config" in capsys.readouterr().err

    bad_toml = tmp_path / "bad.toml"
    bad_toml.write_text("budgets = [", encoding="utf-8")
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--config", str(bad_toml)]) == 1
    )
    assert "invalid TOML" in capsys.readouterr().err

    not_table = tmp_path / "not_table.toml"
    not_table.write_text('budgets = "wrong"\n', encoding="utf-8")
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--config", str(not_table)]) == 1
    )
    assert "[budgets] must be a table" in capsys.readouterr().err

    bad_values = tmp_path / "bad_values.toml"
    bad_values.write_text(
        'total_max_bytes = true\n[budgets]\n"dist/*.bundle" = false\n', encoding="utf-8"
    )
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--config", str(bad_values)]) == 1
    )
    err = capsys.readouterr().err
    assert "must be a positive integer" in err
    assert "total_max_bytes must be a positive integer" in err

    good_cfg = tmp_path / "budgets.toml"
    good_cfg.write_text(
        'total_max_bytes = 250\n[budgets]\n"dist/*.bundle" = 200\n', encoding="utf-8"
    )
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--config", str(good_cfg)]) == 0
    )
    assert "bundles within budget (190 bytes total)" in capsys.readouterr().out

    no_total_cfg = tmp_path / "budgets_no_total.toml"
    no_total_cfg.write_text('[budgets]\n"dist/*.bundle" = 200\n', encoding="utf-8")
    assert (
        hac.main(["check-bundle-budget", "--root", str(tmp_path), "--config", str(no_total_cfg)])
        == 0
    )
    assert "bundles within budget (190 bytes total)" in capsys.readouterr().out

    assert (
        hac.main(
            [
                "check-bundle-budget",
                "--root",
                str(tmp_path),
                "--config",
                str(good_cfg),
                "--total-max",
                "100",
            ]
        )
        == 1
    )
    assert "total bundle budget exceeded" in capsys.readouterr().err
