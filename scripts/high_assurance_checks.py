#!/usr/bin/env python3
from __future__ import annotations

import argparse
import ipaddress
import json
import re
import shlex
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import urlsplit

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

ERROR_LEAK_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "stack-trace",
        re.compile(
            r"Traceback \(most recent call last\):"
            r"|File \"[^\"]+\", line \d+"
            r"|\n[ \t]+at [^\n]+\([^\n)]+:\d+"
            r"|stack backtrace:"
            r"|\bpanic:\s",
        ),
    ),
    (
        "internal-path",
        re.compile(
            r"(?:^|[\s\"'=(])/(?:home|Users|srv|var|opt|app|workspace|etc|root)/[^\s\"')>]+",
        ),
    ),
    (
        "credential-pattern",
        re.compile(
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----"
            r"|\bBearer[ \t]+[A-Za-z0-9._\-+/=]{8,}"
            r"|\bAKIA[0-9A-Z]{16}\b"
            r"|\bsk_live_[A-Za-z0-9]{8,}\b"
            r"|\bgh[pousr]_[A-Za-z0-9]{20,}\b"
            r"|\b(?:api[_-]?key|secret|passwd|auth[_-]?token)"
            r"[ \t]*[:=][ \t]*[\"']?[A-Za-z0-9._\-+/=]{8,}",
            re.IGNORECASE,
        ),
    ),
)

SEMVER_PATTERN = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)(?:[-+][^\s]+)?$")
ALLOWED_DEFAULT_SCHEMES = frozenset({"http", "https"})
BLOCKED_HOST_EXACT = frozenset({"localhost", "metadata.google.internal", "metadata"})
BLOCKED_HOST_SUFFIXES = (".localhost", ".local", ".internal")
PROBE_FIELD = "__ratchet_forward_compat_probe__"
PROBE_VALUE = "additive-v-next"


MAX_IPV4_INT = 0xFFFFFFFF


@dataclass(frozen=True)
class WireCompatOptions:
    base_version: str | None = None
    head_version: str | None = None
    reader_cmd: str | None = None
    payload_path: Path | None = None


@dataclass(frozen=True)
class FieldSpec:
    field_type: str
    required: bool


def scan_error_envelope(text: str) -> tuple[str, ...]:
    return tuple(kind for kind, pattern in ERROR_LEAK_PATTERNS if pattern.search(text))


def check_error_envelopes(samples: Sequence[Path]) -> tuple[int, list[str]]:
    if not samples:
        return 0, ["no error envelope samples provided"]
    checked = 0
    findings: list[str] = []
    for sample in samples:
        if not sample.is_file():
            findings.append(f"{sample}: missing sample file")
            continue
        text = sample.read_text(encoding="utf-8")
        checked += 1
        leaks = scan_error_envelope(text)
        if leaks:
            findings.append(f"{sample}: leaked {', '.join(leaks)}")
    return checked, findings


def parse_semver(raw: str) -> tuple[int, int, int] | None:
    match = SEMVER_PATTERN.match(raw.strip())
    if match is None:
        return None
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def _normalize_fields(
    schema: Mapping[str, object], label: str
) -> tuple[dict[str, FieldSpec], list[str]]:
    raw_fields = schema.get("fields")
    if not isinstance(raw_fields, dict):
        return {}, [f"{label}: schema must define a 'fields' object"]
    parsed: dict[str, FieldSpec] = {}
    errors: list[str] = []
    for name, spec in raw_fields.items():
        if isinstance(spec, str):
            parsed[str(name)] = FieldSpec(field_type=spec, required=False)
        elif isinstance(spec, dict) and isinstance(spec.get("type"), str):
            parsed[str(name)] = FieldSpec(
                field_type=spec["type"],
                required=bool(spec.get("required", False)),
            )
        else:
            errors.append(f"{label}: field '{name}' must be a type string or {{type, required}}")
    return parsed, errors


def _load_json_object(path: Path, label: str) -> tuple[dict[str, object] | None, str | None]:
    if not path.is_file():
        return None, f"{label}: missing file {path}"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except ValueError as err:
        return None, f"{label}: invalid JSON in {path}: {err}"
    if not isinstance(data, dict):
        return None, f"{label}: JSON root in {path} must be an object"
    return data, None


def _breaking_changes(
    base_fields: Mapping[str, FieldSpec],
    head_fields: Mapping[str, FieldSpec],
) -> list[str]:
    changes: list[str] = []
    for name, base_spec in sorted(base_fields.items()):
        head_spec = head_fields.get(name)
        if head_spec is None:
            changes.append(f"removed field '{name}'")
        elif head_spec.field_type != base_spec.field_type:
            changes.append(
                f"changed type of field '{name}' from '{base_spec.field_type}'"
                f" to '{head_spec.field_type}'"
            )
        elif head_spec.required and not base_spec.required:
            changes.append(f"tightened field '{name}' from optional to required")
    for name, head_spec in sorted(head_fields.items()):
        if name not in base_fields and head_spec.required:
            changes.append(f"added required field '{name}'")
    return changes


def _rejects_unknown_fields(schema: Mapping[str, object]) -> bool:
    return (
        schema.get("additionalProperties") is False
        or schema.get("unknown_fields") == "reject"
        or schema.get("strict") is True
    )


def _sample_value(field_type: str) -> object:
    samples: dict[str, object] = {
        "string": "sample",
        "integer": 1,
        "number": 1.0,
        "boolean": True,
        "array": [],
        "object": {},
    }
    return samples.get(field_type, "sample")


def _probe_reader_cmd(
    reader_cmd: str,
    head_fields: Mapping[str, FieldSpec],
    payload_path: Path | None,
) -> str | None:
    if payload_path is not None:
        payload_obj, err = _load_json_object(payload_path, "payload")
        if err is not None or payload_obj is None:
            return err
        payload = dict(payload_obj)
    else:
        payload = {
            name: _sample_value(spec.field_type) for name, spec in sorted(head_fields.items())
        }
    payload[PROBE_FIELD] = PROBE_VALUE
    argv = shlex.split(reader_cmd)
    if not argv:
        return "reader-cmd: empty command"
    completed = subprocess.run(
        argv,
        input=json.dumps(payload),
        text=True,
        capture_output=True,
        check=False,
    )
    if completed.returncode != 0:
        detail = (completed.stderr or completed.stdout).strip()
        suffix = f": {detail}" if detail else ""
        return f"N-1 reader rejected additive unknown field '{PROBE_FIELD}'{suffix}"
    return None


def _resolve_versions(
    base_schema: Mapping[str, object],
    head_schema: Mapping[str, object],
    *,
    base_override: str | None,
    head_override: str | None,
) -> tuple[tuple[int, int, int] | None, tuple[int, int, int] | None, list[str]]:
    raw_base = base_override if base_override is not None else base_schema.get("version")
    raw_head = head_override if head_override is not None else head_schema.get("version")
    errors: list[str] = []
    base_ver = parse_semver(raw_base) if isinstance(raw_base, str) else None
    head_ver = parse_semver(raw_head) if isinstance(raw_head, str) else None
    if base_ver is None:
        errors.append(f"base-schema: invalid or missing SemVer version {raw_base!r}")
    if head_ver is None:
        errors.append(f"head-schema: invalid or missing SemVer version {raw_head!r}")
    return base_ver, head_ver, errors


def check_wire_compat(
    base_schema_path: Path,
    head_schema_path: Path,
    *,
    options: WireCompatOptions | None = None,
) -> list[str]:
    cfg = options or WireCompatOptions()
    base_schema, base_err = _load_json_object(base_schema_path, "base-schema")
    head_schema, head_err = _load_json_object(head_schema_path, "head-schema")
    errors = [err for err in (base_err, head_err) if err is not None]
    if errors or base_schema is None or head_schema is None:
        return errors
    base_fields, base_field_errs = _normalize_fields(base_schema, "base-schema")
    head_fields, head_field_errs = _normalize_fields(head_schema, "head-schema")
    base_ver, head_ver, ver_errs = _resolve_versions(
        base_schema,
        head_schema,
        base_override=cfg.base_version,
        head_override=cfg.head_version,
    )
    errors = [*base_field_errs, *head_field_errs, *ver_errs]
    if errors or base_ver is None or head_ver is None:
        return errors

    findings: list[str] = []
    breaking = _breaking_changes(base_fields, head_fields)
    if breaking and head_ver[0] <= base_ver[0]:
        joined = "; ".join(breaking)
        findings.append(
            f"breaking wire change without major version bump"
            f" ({base_ver[0]}.{base_ver[1]}.{base_ver[2]}"
            f" -> {head_ver[0]}.{head_ver[1]}.{head_ver[2]}): {joined}"
        )
    if _rejects_unknown_fields(base_schema):
        findings.append("N-1 base schema rejects additive unknown fields")
    if cfg.reader_cmd is not None:
        probe_err = _probe_reader_cmd(cfg.reader_cmd, head_fields, cfg.payload_path)
        if probe_err is not None:
            findings.append(probe_err)
    return findings


def _parse_numeric_host(host: str) -> ipaddress.IPv4Address | ipaddress.IPv6Address | None:
    try:
        return ipaddress.ip_address(host)
    except ValueError:
        pass
    try:
        numeric = int(host, 0)
    except ValueError:
        return None
    if 0 <= numeric <= MAX_IPV4_INT:
        return ipaddress.IPv4Address(numeric)
    return None


def _ip_refusal_reason(address: ipaddress.IPv4Address | ipaddress.IPv6Address) -> str | None:
    if isinstance(address, ipaddress.IPv6Address) and address.ipv4_mapped is not None:
        mapped_reason = _ip_refusal_reason(address.ipv4_mapped)
        return f"ipv4-mapped {mapped_reason}" if mapped_reason is not None else None
    if address.is_loopback:
        return "loopback address"
    if address.is_link_local:
        return "link-local/metadata address"
    if address.is_private:
        return "private address"
    if not address.is_global:
        return "non-global address"
    return None


def ssrf_target_problem(
    target: str,
    *,
    allowed_schemes: frozenset[str] = ALLOWED_DEFAULT_SCHEMES,
) -> str | None:
    raw = target.strip()
    if not raw:
        return "empty target"
    if "://" in raw:
        parsed = urlsplit(raw)
        scheme = parsed.scheme.lower()
        if scheme not in allowed_schemes:
            return f"disallowed scheme '{scheme}'"
        host = parsed.hostname
    else:
        host = raw.strip("[]")
    if not host:
        return "missing hostname"
    normalized = host.rstrip(".").lower()
    if normalized in BLOCKED_HOST_EXACT or normalized.endswith(BLOCKED_HOST_SUFFIXES):
        return f"blocked internal hostname '{normalized}'"
    address = _parse_numeric_host(normalized)
    if address is not None:
        return _ip_refusal_reason(address)
    return None


def check_ssrf_targets(
    targets: Sequence[str],
    *,
    allowed_schemes: frozenset[str] = ALLOWED_DEFAULT_SCHEMES,
) -> tuple[int, list[str]]:
    if not targets:
        return 0, ["no outbound targets provided"]
    findings: list[str] = []
    for target in targets:
        problem = ssrf_target_problem(target, allowed_schemes=allowed_schemes)
        if problem is not None:
            findings.append(f"SSRF target refused: {target} ({problem})")
    return len(targets), findings


def parse_budget_spec(raw: str) -> tuple[str, int] | None:
    pattern, sep, limit_text = raw.rpartition("=")
    if not sep or not pattern.strip():
        return None
    try:
        limit = int(limit_text.strip())
    except ValueError:
        return None
    if limit <= 0:
        return None
    return pattern.strip(), limit


def _load_budget_config(config_path: Path) -> tuple[list[tuple[str, int]], int | None, list[str]]:
    if not config_path.is_file():
        return [], None, [f"missing budget config {config_path}"]
    try:
        data = tomllib.loads(config_path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as err:
        return [], None, [f"invalid TOML in {config_path}: {err}"]
    raw_budgets = data.get("budgets", {})
    if not isinstance(raw_budgets, dict):
        return [], None, [f"{config_path}: [budgets] must be a table"]
    rules: list[tuple[str, int]] = []
    errors: list[str] = []
    for glob_pattern, limit in raw_budgets.items():
        if isinstance(limit, bool) or not isinstance(limit, int) or limit <= 0:
            errors.append(f"{config_path}: budget for '{glob_pattern}' must be a positive integer")
        else:
            rules.append((str(glob_pattern), limit))
    total_raw = data.get("total_max_bytes")
    total_max: int | None = None
    if total_raw is not None:
        if isinstance(total_raw, bool) or not isinstance(total_raw, int) or total_raw <= 0:
            errors.append(f"{config_path}: total_max_bytes must be a positive integer")
        else:
            total_max = total_raw
    return rules, total_max, errors


def check_bundle_budget(
    root: Path,
    rules: Sequence[tuple[str, int]],
    *,
    total_max: int | None = None,
) -> tuple[int, list[str]]:
    if not rules:
        return 0, ["no bundle budget rules configured"]
    findings: list[str] = []
    matched_sizes: dict[Path, int] = {}
    for pattern, ceiling in rules:
        files = sorted(path for path in root.glob(pattern) if path.is_file())
        if not files:
            findings.append(f"bundle budget glob '{pattern}' matched 0 files")
            continue
        group_bytes = 0
        for file_path in files:
            size = file_path.stat().st_size
            matched_sizes[file_path] = size
            group_bytes += size
        if group_bytes > ceiling:
            findings.append(
                f"bundle budget exceeded for '{pattern}': {group_bytes} bytes > {ceiling} bytes"
            )
    total_bytes = sum(matched_sizes.values())
    if total_max is not None and total_bytes > total_max:
        findings.append(f"total bundle budget exceeded: {total_bytes} bytes > {total_max} bytes")
    return total_bytes, findings


def _report_result(findings: Sequence[str], green_message: str) -> int:
    if findings:
        for line in findings:
            print(f"high-assurance: red: {line}", file=sys.stderr)
        return 1
    print(f"high-assurance: green: {green_message}")
    return 0


def _run_error_envelope(options: argparse.Namespace) -> int:
    checked, findings = check_error_envelopes(options.samples)
    return _report_result(findings, f"checked {checked} error envelope sample(s) with 0 leaks")


def _run_wire_compat(options: argparse.Namespace) -> int:
    findings = check_wire_compat(
        options.base_schema,
        options.head_schema,
        options=WireCompatOptions(
            base_version=options.base_version,
            head_version=options.head_version,
            reader_cmd=options.reader_cmd,
            payload_path=options.payload,
        ),
    )
    return _report_result(findings, "wire schema and N-1 forward compatibility hold")


def _run_ssrf_target(options: argparse.Namespace) -> int:
    targets = list(options.targets)
    if options.targets_file is not None:
        if not options.targets_file.is_file():
            return _report_result([f"missing targets file {options.targets_file}"], "")
        targets.extend(
            line.strip()
            for line in options.targets_file.read_text(encoding="utf-8").splitlines()
            if line.strip()
        )
    schemes = frozenset(
        item.strip().lower() for item in options.allow_schemes.split(",") if item.strip()
    )
    checked, findings = check_ssrf_targets(targets, allowed_schemes=schemes)
    return _report_result(findings, f"verified {checked} outbound target(s) against SSRF policy")


def _run_bundle_budget(options: argparse.Namespace) -> int:
    rules: list[tuple[str, int]] = []
    total_max: int | None = options.total_max
    errors: list[str] = []
    if options.config is not None:
        cfg_rules, cfg_total, cfg_errors = _load_budget_config(options.config)
        rules.extend(cfg_rules)
        errors.extend(cfg_errors)
        if total_max is None:
            total_max = cfg_total
    for raw in options.budgets:
        parsed = parse_budget_spec(raw)
        if parsed is None:
            errors.append(f"invalid --budget '{raw}'; expected GLOB=MAX_BYTES with MAX_BYTES > 0")
        else:
            rules.append(parsed)
    if errors:
        return _report_result(errors, "")
    total_bytes, findings = check_bundle_budget(options.root, rules, total_max=total_max)
    return _report_result(findings, f"bundles within budget ({total_bytes} bytes total)")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="high_assurance_checks.py")
    sub = parser.add_subparsers(dest="command", required=True)

    env_cmd = sub.add_parser("check-error-envelope")
    env_cmd.add_argument("--sample", type=Path, action="append", default=[], dest="samples")
    env_cmd.set_defaults(handler=_run_error_envelope)

    wire_cmd = sub.add_parser("check-wire-compat")
    wire_cmd.add_argument("--base-schema", type=Path, required=True)
    wire_cmd.add_argument("--head-schema", type=Path, required=True)
    wire_cmd.add_argument("--base-version")
    wire_cmd.add_argument("--head-version")
    wire_cmd.add_argument("--reader-cmd")
    wire_cmd.add_argument("--payload", type=Path)
    wire_cmd.set_defaults(handler=_run_wire_compat)

    ssrf_cmd = sub.add_parser("check-ssrf-target")
    ssrf_cmd.add_argument("--target", action="append", default=[], dest="targets")
    ssrf_cmd.add_argument("--targets-file", type=Path)
    ssrf_cmd.add_argument("--allow-schemes", default="http,https")
    ssrf_cmd.set_defaults(handler=_run_ssrf_target)

    bundle_cmd = sub.add_parser("check-bundle-budget")
    bundle_cmd.add_argument("--root", type=Path, default=Path())
    bundle_cmd.add_argument("--budget", action="append", default=[], dest="budgets")
    bundle_cmd.add_argument("--config", type=Path)
    bundle_cmd.add_argument("--total-max", type=int)
    bundle_cmd.set_defaults(handler=_run_bundle_budget)

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    options = parser.parse_args(list(argv) if argv is not None else None)
    return int(options.handler(options))


if __name__ == "__main__":
    raise SystemExit(main())
