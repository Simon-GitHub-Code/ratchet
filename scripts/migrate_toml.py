#!/usr/bin/env python3
from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

SCHEMA_VERSION = 1
CONFIG_FILENAME = "ratchet.toml"
BACKTICK_RE = re.compile(r"`([^`]+)`")
BARE_KEY_RE = re.compile(r"^[A-Za-z0-9_-]+$")
RECIPE_NAME_RE = re.compile(r"^[A-Za-z0-9_-]+$")
VALID_TIERS = frozenset({"0", "1", "2", "off-ci"})
ARCH_COLS = 3
SUITE_COLS = 4
GATE_COLS = 5


@dataclass(frozen=True)
class ProjectData:
    name: str
    ratchet_version: str
    schema_version: int
    application_types: tuple[str, ...]
    lifecycle: str
    merge: str
    default_branch: str


@dataclass(frozen=True)
class PartData:
    name: str
    paths: tuple[str, ...]
    depends_on: tuple[str, ...]
    layer: str


@dataclass
class GateData:
    name: str
    question: str
    tier: str
    command: str
    timeout_seconds: int | None
    shards: int | None
    paths: tuple[str, ...]
    tool: str


@dataclass
class CeilingsData:
    tier0_seconds: float | None = None
    tier1_seconds: float | None = None
    tier2_seconds: float | None = None
    decision_points: int | None = None
    architecture_parts: int | None = None
    per_gate: dict[str, float] = field(default_factory=dict)
    thresholds: dict[str, float] = field(default_factory=dict)


@dataclass(frozen=True)
class GuardData:
    name: str
    reason: str
    mode: str
    paths: tuple[str, ...]


@dataclass(frozen=True)
class SuiteData:
    name: str
    tier: str
    command: str
    off_ci: bool
    paths: tuple[str, ...]


@dataclass(frozen=True)
class FormalData:
    name: str
    tool: str
    spec: str
    command: str


@dataclass(frozen=True)
class MigrationData:
    project: ProjectData
    layers: Sequence[str]
    parts: Sequence[PartData]
    gates: Sequence[GateData]
    ceilings: CeilingsData
    guards: Sequence[GuardData]
    suites: Sequence[SuiteData]
    formal: Sequence[FormalData]


@dataclass(frozen=True)
class MigrationResult:
    toml_text: str
    gates_count: int
    guards_count: int
    thresholds_count: int
    bites_count: int
    written_path: Path | None


def _escape_toml_str(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


def _format_key(key: str) -> str:
    return key if BARE_KEY_RE.match(key) else _escape_toml_str(key)


def _format_str_list(items: Sequence[str]) -> str:
    return "[" + ", ".join(_escape_toml_str(item) for item in items) + "]"


def _format_float(value: float) -> str:
    raw = str(float(value))
    return raw if ("." in raw or "e" in raw or "E" in raw) else f"{raw}.0"


def _extract_backticks(text: str) -> list[str]:
    return [
        match.group(1).strip() for match in BACKTICK_RE.finditer(text) if match.group(1).strip()
    ]


def _section_lines(markdown: str, heading: str) -> list[str]:
    level = len(heading) - len(heading.lstrip("#"))
    active = False
    out: list[str] = []
    for line in markdown.splitlines():
        stripped = line.strip()
        if stripped == heading:
            active = True
            continue
        if active and stripped.startswith("#"):
            cur = len(stripped) - len(stripped.lstrip("#"))
            if cur <= level and len(stripped) > cur and stripped[cur] == " ":
                break
        if active:
            out.append(line)
    return out


def _parse_markdown_table(lines: Sequence[str]) -> list[list[str]]:
    rows: list[list[str]] = []
    saw_header = False
    saw_sep = False
    for raw in lines:
        line = raw.strip()
        if not line.startswith("|"):
            if saw_sep:
                break
            continue
        cells = [cell.strip() for cell in line.strip("|").split("|")]
        if not saw_header:
            saw_header = True
            continue
        if not saw_sep:
            if all(cell and set(cell) <= {"-", ":", " "} for cell in cells):
                saw_sep = True
            continue
        rows.append(cells)
    return rows


def _recipe_header_name(stripped: str) -> str | None:
    if ":" not in stripped:
        return None
    head = stripped.split(":", 1)[0].split()
    return head[0] if head and RECIPE_NAME_RE.match(head[0]) else None


def _parse_justfile(text: str) -> tuple[dict[str, str], dict[str, list[str]]]:
    recipes: dict[str, str] = {}
    variables: dict[str, list[str]] = {}
    current_name: str | None = None
    current_body: list[str] = []

    def flush() -> None:
        nonlocal current_name
        if current_name is not None and current_body:
            recipes[current_name] = " && ".join(current_body)
        current_body.clear()
        current_name = None

    for line in text.splitlines():
        if line.startswith(("    ", "\t")):
            cmd = line.strip().lstrip("@").strip()
            if current_name is not None and cmd:
                current_body.append(cmd)
            continue
        flush()
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if ":=" in stripped:
            lhs, rhs = stripped.split(":=", 1)
            variables[lhs.strip()] = rhs.strip().strip("\"'").split()
        else:
            current_name = _recipe_header_name(stripped)
    flush()
    return recipes, variables


def _parse_project(root: Path, binding: str) -> ProjectData:
    name = root.name or "project"
    version = ratchet_bin.plugin_version()
    default_branch = "main"
    app_types: list[str] = []
    lifecycle = "draft"
    merge = "agent"
    for raw in binding.splitlines():
        line = raw.strip()
        if line.startswith("- Ratchet plugin:"):
            tokens = line.removeprefix("- Ratchet plugin:").split()
            if tokens and not tokens[0].startswith("<"):
                version = tokens[0]
        elif line.startswith("- Default branch:"):
            found = _extract_backticks(line)
            if found:
                default_branch = found[0]
        elif line.startswith("- Application types:") and "<" not in line:
            app_types = _extract_backticks(line)
        elif line.startswith("- Life events:") and "deployed" in line:
            lifecycle = "deployed"
        elif line.startswith("- Merge:") and "owner-only" in line.lower():
            merge = "owner"
    return ProjectData(
        name=name,
        ratchet_version=version,
        schema_version=SCHEMA_VERSION,
        application_types=tuple(app_types),
        lifecycle=lifecycle,
        merge=merge,
        default_branch=default_branch,
    )


def _parse_architecture(binding: str) -> tuple[list[str], list[PartData]]:
    layers: list[str] = []
    parts: list[PartData] = []
    for row in _parse_markdown_table(_section_lines(binding, "## Architecture")):
        if len(row) < ARCH_COLS:
            continue
        name = row[0].strip()
        if not name or name.startswith("<"):
            continue
        paths = tuple(_extract_backticks(row[1]))
        deps_raw = row[2].strip()
        deps = (
            ()
            if deps_raw.lower() in {"", "nothing", "none"}
            else tuple(item.strip().strip("`") for item in deps_raw.split(",") if item.strip())
        )
        layers.append(name)
        parts.append(PartData(name=name, paths=paths, depends_on=deps, layer=name))
    return layers, parts


def _parse_gate_reads(binding: str) -> dict[str, list[str]]:
    reads: dict[str, list[str]] = {}
    for raw in _section_lines(binding, "## What each gate reads"):
        line = raw.strip()
        if not line.startswith("- ") or ":" not in line:
            continue
        gate, rhs = line[2:].split(":", 1)
        items = _extract_backticks(rhs) or [p.strip() for p in rhs.split(",") if p.strip()]
        if items:
            reads[gate.strip()] = items
    return reads


def _parse_shards(binding: str) -> int | None:
    for raw in _section_lines(binding, "## Speed"):
        line = raw.strip()
        if line.startswith("- Shards:"):
            token = line.removeprefix("- Shards:").strip()
            if token.isdigit():
                return int(token)
    return None


def _resolve_command(entry_point: str, gate_name: str, recipes: Mapping[str, str]) -> str:
    body = recipes.get(gate_name)
    if body and "{{" not in body and "RATCHET_PLUGIN" not in body:
        return body
    return entry_point


def _parse_gates(
    binding: str,
    recipes: Mapping[str, str],
    variables: Mapping[str, list[str]],
) -> list[GateData]:
    reads = _parse_gate_reads(binding)
    default_shards = _parse_shards(binding)
    sharded = set(variables.get("tier1_sharded", [])) | set(variables.get("tier2_sharded", []))
    gates: list[GateData] = []
    seen: set[str] = set()
    for row in _parse_markdown_table(_section_lines(binding, "## Gates")):
        if len(row) < GATE_COLS:
            continue
        question, tool, tier_raw, _, entry_raw = (cell.strip() for cell in row[:GATE_COLS])
        if not tool or tool.startswith(("none", "later:")) or question.startswith("<"):
            continue
        bt = _extract_backticks(entry_raw)
        entry_point = bt[0] if bt else entry_raw
        parts = entry_point.split()
        if not parts:
            continue
        name = parts[-1]
        if name in seen:
            continue
        seen.add(name)
        tier = tier_raw if tier_raw in VALID_TIERS else "off-ci"
        gates.append(
            GateData(
                name=name,
                question=question,
                tier=tier,
                command=_resolve_command(entry_point, name, recipes),
                timeout_seconds=None,
                shards=default_shards if name in sharded else None,
                paths=tuple(reads.get(name, [])),
                tool=tool,
            )
        )
    return gates


def _parse_suites(binding: str, gates: Sequence[GateData]) -> list[SuiteData]:
    gate_tiers = {g.name: g.tier for g in gates}
    suites: list[SuiteData] = []
    for row in _parse_markdown_table(_section_lines(binding, "### Suites")):
        if len(row) < SUITE_COLS:
            continue
        name = row[0].strip()
        if not name or name.startswith(("<", "none")):
            continue
        gate_bt = _extract_backticks(row[1])
        gate_cmd = gate_bt[0] if gate_bt else row[1].strip()
        gate_name = gate_cmd.split()[-1] if gate_cmd.split() else ""
        tier = gate_tiers.get(gate_name, "1")
        paths = tuple(_extract_backticks(row[2]))
        run_bt = _extract_backticks(row[3])
        command = run_bt[0] if run_bt else gate_cmd
        suites.append(
            SuiteData(name=name, tier=tier, command=command, off_ci=tier == "off-ci", paths=paths)
        )
    return suites


def _parse_formal(binding: str) -> list[FormalData]:
    for raw in _section_lines(binding, "## Formal verification"):
        line = raw.strip()
        if line.startswith("- Model:") and "<" not in line:
            return [
                FormalData(name=f"formal-{idx}", tool="formal", spec=spec, command="just formal")
                for idx, spec in enumerate(_extract_backticks(line), 1)
            ]
    return []


def _flatten_numbers(prefix: str, value: object, out: dict[str, float]) -> None:
    if isinstance(value, bool):
        return
    if isinstance(value, (int, float)):
        out[prefix] = float(value)
    elif isinstance(value, dict):
        for key, item in sorted(value.items()):
            next_prefix = f"{prefix}.{key}" if prefix else str(key)
            _flatten_numbers(next_prefix, item, out)


def _apply_seconds_ceilings(
    seconds: Mapping[str, object],
    ceilings: CeilingsData,
    gates: Sequence[GateData],
) -> int:
    count = 0
    for key, raw_val in sorted(seconds.items()):
        if isinstance(raw_val, bool) or not isinstance(raw_val, (int, float)):
            continue
        num = float(raw_val)
        count += 1
        if key == "tier0":
            ceilings.tier0_seconds = num
        elif key == "tier1":
            ceilings.tier1_seconds = num
        elif key == "tier2":
            ceilings.tier2_seconds = num
        else:
            ceilings.per_gate[key] = num
            for gate in gates:
                if gate.name == key and num >= 0:
                    gate.timeout_seconds = int(num)
    return count


def _apply_change_ceilings(change: Mapping[str, object], ceilings: CeilingsData) -> int:
    count = 0
    dp = change.get("decision_points")
    if isinstance(dp, int) and not isinstance(dp, bool) and dp >= 0:
        ceilings.decision_points = dp
        count += 1
    ap = change.get("architecture_parts")
    if isinstance(ap, int) and not isinstance(ap, bool) and ap >= 0:
        ceilings.architecture_parts = ap
        count += 1
    return count


def _parse_thresholds(text: str, gates: Sequence[GateData]) -> tuple[CeilingsData, int]:
    data = tomllib.loads(text)
    ceilings = CeilingsData()
    count = 0
    ceil_section = data.get("ceilings")
    if isinstance(ceil_section, dict):
        seconds = ceil_section.get("seconds")
        if isinstance(seconds, dict):
            count += _apply_seconds_ceilings(seconds, ceilings, gates)
        change = ceil_section.get("change")
        if isinstance(change, dict):
            count += _apply_change_ceilings(change, ceilings)
        for key, val in sorted(ceil_section.items()):
            if key not in {"seconds", "change"}:
                before = len(ceilings.thresholds)
                _flatten_numbers(f"ceilings.{key}", val, ceilings.thresholds)
                count += len(ceilings.thresholds) - before
    for key, val in sorted(data.items()):
        if key != "ceilings":
            before = len(ceilings.thresholds)
            _flatten_numbers(key, val, ceilings.thresholds)
            count += len(ceilings.thresholds) - before
    return ceilings, count


def _parse_guards(text: str) -> list[GuardData]:
    data = tomllib.loads(text)
    guards: list[GuardData] = []
    seen: set[str] = set()
    for group in data.get("group", []):
        if not isinstance(group, dict):
            continue
        name = str(group.get("name", "")).strip()
        if not name or name in seen:
            continue
        seen.add(name)
        edit = group.get("edit")
        mode = "deny" if edit == "deny" else ("additive" if edit == "append" else "immutable")
        paths = tuple(str(p) for p in group.get("paths", []) if isinstance(p, str))
        guards.append(
            GuardData(name=name, reason=str(group.get("reason", "")), mode=mode, paths=paths)
        )
    for door in data.get("door", []):
        if not isinstance(door, dict):
            continue
        raw_name = str(door.get("name", "")).strip()
        if not raw_name:
            continue
        name = f"door-{raw_name}" if raw_name in seen else raw_name
        seen.add(name)
        paths = tuple(str(p) for p in door.get("paths", []) if isinstance(p, str))
        guards.append(
            GuardData(
                name=name,
                reason=str(door.get("reason", "")),
                mode="immutable",
                paths=paths,
            )
        )
    return guards


def _count_bites(root: Path) -> int:
    bites_path = root / "quality" / "bites.toml"
    if not bites_path.is_file():
        return 0
    data = tomllib.loads(bites_path.read_text(encoding="utf-8"))
    items = data.get("bite", [])
    return len(items) if isinstance(items, list) else 0


def _append_gates_toml(lines: list[str], gates: Sequence[GateData]) -> None:
    for gate in gates:
        lines += [
            "",
            "[[gate]]",
            f"name = {_escape_toml_str(gate.name)}",
            f"question = {_escape_toml_str(gate.question)}",
            f"tier = {_escape_toml_str(gate.tier)}",
            f"command = {_escape_toml_str(gate.command)}",
        ]
        if gate.timeout_seconds is not None:
            lines.append(f"timeout_seconds = {gate.timeout_seconds}")
        if gate.shards is not None:
            lines.append(f"shards = {gate.shards}")
        if gate.paths:
            lines.append(f"paths = {_format_str_list(gate.paths)}")
        if gate.tool:
            lines.append(f"tool = {_escape_toml_str(gate.tool)}")


def _append_ceilings_toml(lines: list[str], ceilings: CeilingsData) -> None:
    has_top = any(
        val is not None
        for val in (
            ceilings.tier0_seconds,
            ceilings.tier1_seconds,
            ceilings.tier2_seconds,
            ceilings.decision_points,
            ceilings.architecture_parts,
        )
    )
    if has_top:
        lines += ["", "[ceilings]"]
        for name, fval in (
            ("tier0_seconds", ceilings.tier0_seconds),
            ("tier1_seconds", ceilings.tier1_seconds),
            ("tier2_seconds", ceilings.tier2_seconds),
        ):
            if fval is not None:
                lines.append(f"{name} = {_format_float(fval)}")
        for name, ival in (
            ("decision_points", ceilings.decision_points),
            ("architecture_parts", ceilings.architecture_parts),
        ):
            if ival is not None:
                lines.append(f"{name} = {ival}")
    if ceilings.per_gate:
        lines += ["", "[ceilings.per_gate]"]
        lines.extend(
            f"{_format_key(k)} = {_format_float(v)}" for k, v in sorted(ceilings.per_gate.items())
        )
    if ceilings.thresholds:
        lines += ["", "[ceilings.thresholds]"]
        lines.extend(
            f"{_format_key(k)} = {_format_float(v)}" for k, v in sorted(ceilings.thresholds.items())
        )


def _append_guards_and_extras_toml(lines: list[str], data: MigrationData) -> None:
    for guard in data.guards:
        lines += ["", "[[guard]]", f"name = {_escape_toml_str(guard.name)}"]
        if guard.reason:
            lines.append(f"reason = {_escape_toml_str(guard.reason)}")
        lines += [
            f"mode = {_escape_toml_str(guard.mode)}",
            f"paths = {_format_str_list(guard.paths)}",
        ]
    for suite in data.suites:
        off_ci = "true" if suite.off_ci else "false"
        lines += [
            "",
            "[[suite]]",
            f"name = {_escape_toml_str(suite.name)}",
            f"tier = {_escape_toml_str(suite.tier)}",
            f"command = {_escape_toml_str(suite.command)}",
            f"off_ci = {off_ci}",
            f"paths = {_format_str_list(suite.paths)}",
        ]
    for item in data.formal:
        lines += [
            "",
            "[[formal]]",
            f"name = {_escape_toml_str(item.name)}",
            f"tool = {_escape_toml_str(item.tool)}",
            f"spec = {_escape_toml_str(item.spec)}",
            f"command = {_escape_toml_str(item.command)}",
        ]


def _render_toml(data: MigrationData) -> str:
    project = data.project
    lines: list[str] = [
        "[project]",
        f"name = {_escape_toml_str(project.name)}",
        f"ratchet_version = {_escape_toml_str(project.ratchet_version)}",
        f"schema_version = {project.schema_version}",
        f"application_types = {_format_str_list(project.application_types)}",
        f"lifecycle = {_escape_toml_str(project.lifecycle)}",
        f"merge = {_escape_toml_str(project.merge)}",
        f"default_branch = {_escape_toml_str(project.default_branch)}",
    ]
    if data.layers or data.parts:
        lines += ["", "[architecture]", f"layers = {_format_str_list(data.layers)}"]
        for part in data.parts:
            lines += [
                "",
                "[[architecture.part]]",
                f"name = {_escape_toml_str(part.name)}",
                f"paths = {_format_str_list(part.paths)}",
                f"depends_on = {_format_str_list(part.depends_on)}",
                f"layer = {_escape_toml_str(part.layer)}",
            ]
    _append_gates_toml(lines, data.gates)
    _append_ceilings_toml(lines, data.ceilings)
    _append_guards_and_extras_toml(lines, data)
    return "\n".join(lines) + "\n"


def migrate_directory(
    root: Path,
    *,
    apply: bool = False,
    output: Path | None = None,
) -> MigrationResult:
    binding_path = root / "docs" / "process" / "binding.md"
    if not binding_path.is_file():
        msg = f"missing legacy binding file: {binding_path}"
        raise FileNotFoundError(msg)
    binding = binding_path.read_text(encoding="utf-8")
    just_path = root / "justfile"
    recipes, variables = (
        _parse_justfile(just_path.read_text(encoding="utf-8")) if just_path.is_file() else ({}, {})
    )
    project = _parse_project(root, binding)
    layers, parts = _parse_architecture(binding)
    gates = _parse_gates(binding, recipes, variables)
    suites = _parse_suites(binding, gates)
    formal = _parse_formal(binding)

    thresholds_path = root / "quality" / "thresholds.toml"
    if thresholds_path.is_file():
        ceilings, thresholds_count = _parse_thresholds(
            thresholds_path.read_text(encoding="utf-8"), gates
        )
    else:
        ceilings, thresholds_count = CeilingsData(), 0

    manifest_path = root / "guards" / "manifest.toml"
    guards = (
        _parse_guards(manifest_path.read_text(encoding="utf-8")) if manifest_path.is_file() else []
    )
    bites_count = _count_bites(root)
    toml_text = _render_toml(
        MigrationData(project, layers, parts, gates, ceilings, guards, suites, formal)
    )
    tomllib.loads(toml_text)

    written_path: Path | None = None
    if apply:
        dest = output if output is not None else root / CONFIG_FILENAME
        dest.write_text(toml_text, encoding="utf-8")
        written_path = dest

    return MigrationResult(
        toml_text=toml_text,
        gates_count=len(gates),
        guards_count=len(guards),
        thresholds_count=thresholds_count,
        bites_count=bites_count,
        written_path=written_path,
    )


def migrate_with_binary(
    root: Path,
    *,
    apply: bool = False,
    output: Path | None = None,
    binary: Path | None = None,
) -> tuple[int, str, str] | None:
    resolved = binary if binary is not None else ratchet_bin.resolve_binary(allow_download=False)
    if resolved is None:
        return None
    cmd = [str(resolved), "migrate", "--from", str(root)]
    if apply:
        cmd.append("--apply")
    if output is not None:
        cmd += ["--output", str(output)]
    done = subprocess.run(cmd, capture_output=True, text=True, check=False)
    return done.returncode, done.stdout, done.stderr


def run_cli(
    root: Path,
    *,
    apply: bool = False,
    output: Path | None = None,
    use_binary: bool = True,
) -> int:
    if use_binary:
        native = migrate_with_binary(root, apply=apply, output=output)
        if native is not None:
            code, out, err = native
            if out:
                sys.stdout.write(out)
            if err:
                sys.stderr.write(err)
            return code
    try:
        result = migrate_directory(root, apply=apply, output=output)
    except (OSError, tomllib.TOMLDecodeError, ValueError) as error:
        sys.stderr.write(f"migrate-toml: {error}\n")
        return 1
    if result.written_path is not None:
        sys.stdout.write(
            f"migrated {result.written_path} "
            f"(gates={result.gates_count}, guards={result.guards_count}, "
            f"thresholds={result.thresholds_count}, bites={result.bites_count})\n"
        )
    else:
        sys.stdout.write(result.toml_text)
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="migrate_toml.py")
    parser.add_argument("--root", "--from", dest="root", type=Path, default=Path())
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--no-binary", action="store_true")
    options = parser.parse_args(list(argv[1:]) if argv is not None else None)
    return run_cli(
        options.root.resolve(),
        apply=options.apply,
        output=options.output,
        use_binary=not options.no_binary,
    )


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
