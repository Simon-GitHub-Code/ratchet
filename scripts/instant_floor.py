#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib
import ratchet_bin
import stack_packs

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

CONFIG_FILENAME = "ratchet.toml"
GUARDS_MANIFEST_REL = Path("guards/manifest.toml")
BITES_REGISTRY_REL = Path("quality/bites.toml")
SCHEMA_VERSION = 1
DEFAULT_TIER0_SECONDS = 60.0
DEFAULT_TIER1_SECONDS = 300.0
DEFAULT_TIER2_SECONDS = 900.0
DEFAULT_DECISION_POINTS = 100
DEFAULT_ARCHITECTURE_PARTS = 4
FLOOR_TIER0_GATES = ("format", "lint", "types", "secrets")
COARSE_PACK_TRIGGERS = frozenset({"service", "cli", "library", "web-ui"})
IGNORED_SCAN_DIRS = frozenset(
    {
        ".git",
        "target",
        ".venv",
        "node_modules",
        "__pycache__",
        ".ratchet",
        "guards",
        "quality",
    }
)

BUILTIN_TRIGGERS: tuple[tuple[str, tuple[str, ...], tuple[str, ...]], ...] = (
    (
        "code:entry-point",
        (
            "routes/**",
            "**/routes/**",
            "api/**",
            "**/api/**",
            "handlers/**",
            "**/handlers/**",
            "endpoints/**",
            "**/endpoints/**",
            "schemas/**",
            "**/schemas/**",
            "cmd/**",
        ),
        ("wire-compat",),
    ),
    (
        "code:stored-format",
        (
            "migrations/**",
            "**/migrations/**",
            "db/**",
            "**/persistence/**",
        ),
        ("persistence",),
    ),
    (
        "code:outbound-call",
        (
            "clients/**",
            "**/clients/**",
            "http/**",
            "**/http/**",
            "tests/security/**",
        ),
        ("ssrf-envelope",),
    ),
    (
        "code:user-interface",
        (
            "**/*.tsx",
            "**/*.jsx",
            "e2e/**",
            "ui/**",
        ),
        ("ui-e2e", "bundle-budget"),
    ),
)

FALLBACK_GATE_META: dict[str, tuple[str, str, int]] = {
    "format": ("Is every file in one canonical form?", "0", 30),
    "lint": ("Does the code break any rule a linter can state?", "0", 30),
    "types": ("Is every type as strict as the language allows?", "0", 60),
    "secrets": ("Is anything secret in the commit, tree, or history?", "0", 30),
    "unit": ("Does the code do what its tests claim?", "1", 300),
    "wire-compat": ("Do the published interfaces and wire schemas match the code?", "1", 180),
    "persistence": ("Does old persisted data still load and enforce schema integrity?", "1", 180),
    "ssrf-envelope": (
        "Do HTTP boundaries reject SSRF targets and enforce typed error envelopes?",
        "1",
        180,
    ),
    "ui-e2e": ("Do real browser journeys render, respond, and stay accessible?", "1", 300),
}


class InstantFloorError(ValueError):
    pass


@dataclass(frozen=True)
class TriggerDelta:
    application_type: str
    matched_files: tuple[str, ...]
    added_gates: tuple[str, ...]


@dataclass(frozen=True)
class AdoptResult:
    detected_packs: tuple[str, ...]
    selected_pack: str | None
    fallback: str | None
    applied: bool
    application_types: tuple[str, ...]
    gates: tuple[str, ...]
    written_paths: tuple[Path, ...]
    toml: str
    guards_manifest_toml: str
    bites_toml: str


@dataclass(frozen=True)
class SafeguardResult:
    selected_pack: str | None
    matched_triggers: tuple[TriggerDelta, ...]
    added_application_types: tuple[str, ...]
    added_gates: tuple[str, ...]
    added_bites: tuple[str, ...]
    applied: bool
    written_paths: tuple[Path, ...]
    toml: str
    bites_toml_delta: str


def _toml_str(value: str) -> str:
    return json.dumps(value)


def _toml_key(key: str) -> str:
    if key and all(ch.isalnum() or ch in {"_", "-"} for ch in key):
        return key
    return _toml_str(key)


def _toml_str_list(items: Sequence[str]) -> str:
    return "[" + ", ".join(_toml_str(item) for item in items) + "]"


def _str_list(mapping: Mapping[str, object], key: str) -> list[str]:
    raw = mapping.get(key)
    return [str(item) for item in raw] if isinstance(raw, list) else []


def _infer_project_name(repo_dir: Path) -> str:
    name = repo_dir.name or repo_dir.resolve().name
    return name or "project"


def _fallback_gate(name: str) -> dict[str, object]:
    question, tier, timeout = FALLBACK_GATE_META.get(
        name, ("Does the safeguard gate pass?", "1", 180)
    )
    return {
        "name": name,
        "question": question,
        "tier": tier,
        "command": f"echo 'bind: {name}'",
        "timeout_seconds": timeout,
        "paths": [],
        "tool": "unassigned",
    }


def _gate_from_pack(
    gate: Mapping[str, object], name_override: str | None = None
) -> dict[str, object]:
    out: dict[str, object] = {
        "name": str(gate["name"]) if name_override is None else name_override,
        "question": str(gate.get("question", "")),
        "tier": str(gate.get("tier", "0")),
        "command": str(gate.get("command", "")),
        "tool": str(gate.get("tool", "")),
    }
    if "timeout_seconds" in gate:
        out["timeout_seconds"] = gate["timeout_seconds"]
    if "shards" in gate:
        out["shards"] = gate["shards"]
    raw_paths = gate.get("paths")
    if isinstance(raw_paths, list) and raw_paths:
        out["paths"] = [str(p) for p in raw_paths]
    return out


def _instant_floor_gates(pack: stack_packs.VerifiedPack | None) -> list[dict[str, object]]:
    if pack is None:
        return [_fallback_gate(name) for name in (*FLOOR_TIER0_GATES, "unit")]
    gates: list[dict[str, object]] = []
    for wanted in FLOOR_TIER0_GATES:
        match = next(
            (g for g in pack.manifest.gates if g.get("name") == wanted and g.get("tier") == "0"),
            None,
        )
        if match is not None:
            gates.append(_gate_from_pack(match))
    unit_match = next(
        (g for g in pack.manifest.gates if g.get("name") in {"unit", "test"}),
        None,
    )
    if unit_match is not None:
        gates.append(_gate_from_pack(unit_match, name_override="unit"))
    return gates


def _core_guards() -> list[dict[str, object]]:
    return [
        {
            "name": "ratchet-core",
            "reason": "Guard manifest and declarative ratchet configuration belong to the owner.",
            "mode": "immutable",
            "paths": [GUARDS_MANIFEST_REL.as_posix(), CONFIG_FILENAME],
        },
        {
            "name": "test-contracts",
            "reason": "Contract and ground-truth tests lock promised behavior (additive only).",
            "mode": "additive",
            "paths": ["tests/contracts/**", "tests/ground-truth/**"],
        },
    ]


def render_guards_manifest_toml() -> str:
    return (
        "[[group]]\n"
        'name = "ratchet-core"\n'
        'reason = "Guard manifest and declarative ratchet configuration belong to the owner."\n'
        "paths = [\n"
        '    "guards/manifest.toml",\n'
        '    "ratchet.toml",\n'
        "]\n\n"
        "[[group]]\n"
        'name = "test-contracts"\n'
        'reason = "Contract and ground-truth tests lock promised behavior (additive only)."\n'
        'edit = "append"\n'
        "paths = [\n"
        '    "tests/contracts/**",\n'
        '    "tests/ground-truth/**",\n'
        "]\n"
    )


def _render_gate_block(gate: Mapping[str, object]) -> list[str]:
    lines = ["", "[[gate]]", f"name = {_toml_str(str(gate['name']))}"]
    question = str(gate.get("question", ""))
    if question:
        lines.append(f"question = {_toml_str(question)}")
    lines.append(f"tier = {_toml_str(str(gate.get('tier', '0')))}")
    lines.append(f"command = {_toml_str(str(gate.get('command', '')))}")
    timeout = gate.get("timeout_seconds")
    if isinstance(timeout, int) and not isinstance(timeout, bool):
        lines.append(f"timeout_seconds = {timeout}")
    shards = gate.get("shards")
    if isinstance(shards, int) and not isinstance(shards, bool):
        lines.append(f"shards = {shards}")
    paths = gate.get("paths")
    if isinstance(paths, list) and paths:
        lines.append(f"paths = {_toml_str_list([str(p) for p in paths])}")
    tool = str(gate.get("tool", ""))
    if tool:
        lines.append(f"tool = {_toml_str(tool)}")
    return lines


def _render_ceilings_blocks(ceilings: Mapping[str, object]) -> list[str]:
    lines: list[str] = []
    scalar_keys = (
        ("tier0_seconds", True),
        ("tier1_seconds", True),
        ("tier2_seconds", True),
        ("decision_points", False),
        ("architecture_parts", False),
    )
    present = [(k, is_float) for k, is_float in scalar_keys if k in ceilings]
    if present:
        lines.extend(["", "[ceilings]"])
        for key, is_float in present:
            raw = ceilings[key]
            val = str(float(raw)) if is_float and isinstance(raw, (int, float)) else str(raw)
            lines.append(f"{key} = {val}")
    for sub in ("per_gate", "thresholds"):
        table = ceilings.get(sub)
        if isinstance(table, dict) and table:
            lines.extend(
                [
                    "",
                    f"[ceilings.{sub}]",
                    *(f"{_toml_key(str(k))} = {float(table[k])}" for k in sorted(table)),
                ]
            )
    return lines


def _project_table(cfg: Mapping[str, object]) -> dict[str, object]:
    raw = cfg.get("project")
    if not isinstance(raw, dict):
        msg = "missing [project] table"
        raise InstantFloorError(msg)
    return raw


def _render_config_toml(cfg: Mapping[str, object]) -> str:
    project = _project_table(cfg)
    app_types = _str_list(project, "application_types")
    schema_raw = project.get("schema_version", SCHEMA_VERSION)
    schema_val = schema_raw if isinstance(schema_raw, int) else SCHEMA_VERSION
    lines = [
        "[project]",
        f"name = {_toml_str(str(project['name']))}",
        f"ratchet_version = {_toml_str(str(project['ratchet_version']))}",
        f"schema_version = {schema_val}",
        f"application_types = {_toml_str_list(app_types)}",
        f"lifecycle = {_toml_str(str(project['lifecycle']))}",
        f"merge = {_toml_str(str(project['merge']))}",
        f"default_branch = {_toml_str(str(project['default_branch']))}",
    ]
    raw_gates = cfg.get("gate")
    if isinstance(raw_gates, list):
        for gate in raw_gates:
            if isinstance(gate, dict):
                lines.extend(_render_gate_block(gate))
    raw_ceilings = cfg.get("ceilings")
    if isinstance(raw_ceilings, dict):
        lines.extend(_render_ceilings_blocks(raw_ceilings))
    raw_guards = cfg.get("guard")
    if isinstance(raw_guards, list):
        for guard in raw_guards:
            if isinstance(guard, dict):
                lines.extend(["", "[[guard]]", f"name = {_toml_str(str(guard['name']))}"])
                reason = str(guard.get("reason", ""))
                if reason:
                    lines.append(f"reason = {_toml_str(reason)}")
                lines.append(f"mode = {_toml_str(str(guard.get('mode', 'immutable')))}")
                guard_paths = _str_list(guard, "paths")
                lines.append(f"paths = {_toml_str_list(guard_paths)}")
    return "\n".join(lines) + "\n"


def _materialize_bites(
    gates: Sequence[Mapping[str, object]],
    pack: stack_packs.VerifiedPack | None,
    existing: set[tuple[str, str]],
) -> list[dict[str, str]]:
    out: list[dict[str, str]] = []
    seen = set(existing)
    for gate in gates:
        gate_name = str(gate["name"])
        matched_any = False
        if pack is not None:
            for bite in pack.manifest.bites:
                bite_gate = str(bite.get("gate", ""))
                if bite_gate == gate_name or (gate_name == "unit" and bite_gate == "test"):
                    matched_any = True
                    bite_name = str(bite.get("name", ""))
                    if (gate_name, bite_name) not in seen:
                        seen.add((gate_name, bite_name))
                        out.append(
                            {
                                "gate": gate_name,
                                "name": bite_name,
                                "proof": str(bite.get("proof", "")),
                                "expect": str(bite.get("expect", "")),
                            }
                        )
        if not matched_any:
            synth_name = f"{gate_name}-bite"
            if (gate_name, synth_name) not in seen:
                seen.add((gate_name, synth_name))
                out.append(
                    {
                        "gate": gate_name,
                        "name": synth_name,
                        "proof": f"{gate_name}-fault",
                        "expect": gate_name,
                    }
                )
    return out


def _render_bites_toml(bites: Sequence[Mapping[str, str]]) -> str:
    blocks: list[str] = []
    for bite in bites:
        bite_name = bite["name"]
        fault_path = f"quality/bites/_ratchet_bite_{bite_name}.txt"
        fault_content = f"ratchet-planted-fault: {bite_name}\n"
        blocks.append(
            "\n".join(
                [
                    "[[bite]]",
                    f"gate = {_toml_str(bite['gate'])}",
                    f"name = {_toml_str(bite_name)}",
                    f"proof = {_toml_str(bite['proof'])}",
                    f"expect = {_toml_str(bite['expect'])}",
                    (
                        f"write = {{ path = {_toml_str(fault_path)}, "
                        f"content = {_toml_str(fault_content)} }}"
                    ),
                ]
            )
            + "\n"
        )
    return "\n".join(blocks)


def _select_pack(
    repo_dir: Path,
    registry_dir: Path,
    explicit_pack_id: str | None,
) -> tuple[tuple[str, ...], stack_packs.VerifiedPack | None]:
    if explicit_pack_id is not None:
        try:
            packs = stack_packs.list_packs(registry_dir, use_binary=False)
        except stack_packs.PackVerificationError as exc:
            raise InstantFloorError(str(exc)) from exc
        found = next((vp for vp in packs if vp.manifest.pack_id == explicit_pack_id), None)
        if found is None:
            msg = f"unknown stack pack '{explicit_pack_id}' in registry"
            raise InstantFloorError(msg)
        return (found.manifest.pack_id,), found
    if not (registry_dir / stack_packs.REGISTRY_FILENAME).is_file():
        return (), None
    try:
        matches = stack_packs.detect_packs(repo_dir, registry_dir, use_binary=False)
    except stack_packs.PackVerificationError as exc:
        raise InstantFloorError(str(exc)) from exc
    detected = tuple(m.pack.manifest.pack_id for m in matches)
    return detected, (matches[0].pack if matches else None)


def _write_text(path: Path, content: str) -> Path:
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    except OSError as exc:
        msg = f"cannot write {path}: {exc}"
        raise InstantFloorError(msg) from exc
    return path


def adopt_instant_floor(
    repo_dir: Path,
    registry_dir: Path | None = None,
    *,
    pack_id: str | None = None,
    apply: bool = False,
    force: bool = False,
) -> AdoptResult:
    reg_dir = stack_packs.DEFAULT_REGISTRY_DIR if registry_dir is None else registry_dir
    config_path = repo_dir / CONFIG_FILENAME
    if apply and not force and config_path.exists():
        msg = f"{config_path} already exists (pass --force to overwrite)"
        raise InstantFloorError(msg)

    detected, selected = _select_pack(repo_dir, reg_dir, pack_id)
    gates = _instant_floor_gates(selected)
    cfg: dict[str, object] = {
        "project": {
            "name": _infer_project_name(repo_dir),
            "ratchet_version": ratchet_bin.plugin_version(),
            "schema_version": SCHEMA_VERSION,
            "application_types": ["code:source"],
            "lifecycle": "draft",
            "merge": "owner",
            "default_branch": "main",
        },
        "gate": gates,
        "ceilings": {
            "tier0_seconds": DEFAULT_TIER0_SECONDS,
            "tier1_seconds": DEFAULT_TIER1_SECONDS,
            "tier2_seconds": DEFAULT_TIER2_SECONDS,
            "decision_points": DEFAULT_DECISION_POINTS,
            "architecture_parts": DEFAULT_ARCHITECTURE_PARTS,
        },
        "guard": _core_guards(),
    }
    toml_text = _render_config_toml(cfg)
    manifest_toml = render_guards_manifest_toml()
    bites = _materialize_bites(gates, selected, set())
    bites_toml = _render_bites_toml(bites)

    written: list[Path] = []
    if apply:
        written.append(_write_text(config_path, toml_text))
        manifest_path = repo_dir / GUARDS_MANIFEST_REL
        if force or not manifest_path.exists():
            written.append(_write_text(manifest_path, manifest_toml))
        bites_path = repo_dir / BITES_REGISTRY_REL
        if force or not bites_path.exists():
            written.append(_write_text(bites_path, bites_toml))

    selected_id = None if selected is None else selected.manifest.pack_id
    return AdoptResult(
        detected_packs=detected,
        selected_pack=selected_id,
        fallback="stack-neutral" if selected_id is None else None,
        applied=apply,
        application_types=("code:source",),
        gates=tuple(str(g["name"]) for g in gates),
        written_paths=tuple(written),
        toml=toml_text,
        guards_manifest_toml=manifest_toml,
        bites_toml=bites_toml,
    )


def _collect_repo_files(repo_dir: Path) -> list[str]:
    files: list[str] = []

    def walk(current: Path, prefix: str) -> None:
        for entry in sorted(current.iterdir(), key=lambda p: p.name):
            if entry.is_dir():
                if entry.name in IGNORED_SCAN_DIRS:
                    continue
                next_prefix = entry.name if not prefix else f"{prefix}/{entry.name}"
                walk(entry, next_prefix)
            else:
                rel = entry.name if not prefix else f"{prefix}/{entry.name}"
                if rel != CONFIG_FILENAME:
                    files.append(rel)

    walk(repo_dir, "")
    return sorted(files)


def _is_auto_scannable_pack_trigger(
    trigger: Mapping[str, object],
    pack: stack_packs.VerifiedPack,
) -> bool:
    app_type = str(trigger.get("application_type", ""))
    if app_type.startswith("code:"):
        return True
    if app_type in COARSE_PACK_TRIGGERS:
        return False
    detect_targets = [*pack.manifest.detect_files, *pack.manifest.detect_lockfiles]
    globs = _str_list(trigger, "globs")
    return not any(gatelib.matches(target, globs) for target in detect_targets)


def _auto_scan_candidates(
    pack: stack_packs.VerifiedPack | None,
) -> list[tuple[str, list[str], list[str]]]:
    out: list[tuple[str, list[str], list[str]]] = []
    seen: set[str] = set()
    if pack is not None:
        for trigger in pack.manifest.triggers:
            app_type = str(trigger.get("application_type", ""))
            if _is_auto_scannable_pack_trigger(trigger, pack) and app_type not in seen:
                seen.add(app_type)
                out.append((app_type, _str_list(trigger, "globs"), _str_list(trigger, "gates")))
    for app_type, globs, gates in BUILTIN_TRIGGERS:
        if app_type not in seen:
            seen.add(app_type)
            out.append((app_type, list(globs), list(gates)))
    return out


def _resolve_explicit_trigger(
    app_type: str,
    pack: stack_packs.VerifiedPack | None,
) -> tuple[str, list[str], list[str]]:
    if pack is not None:
        for trigger in pack.manifest.triggers:
            if trigger.get("application_type") == app_type:
                return (app_type, _str_list(trigger, "globs"), _str_list(trigger, "gates"))
    for b_type, globs, gates in BUILTIN_TRIGGERS:
        if b_type == app_type:
            return (b_type, list(globs), list(gates))
    msg = f"unknown trigger '{app_type}'"
    raise InstantFloorError(msg)


def _resolve_trigger_gates(
    gate_names: Sequence[str],
    pack: stack_packs.VerifiedPack | None,
) -> list[dict[str, object]]:
    if pack is None:
        return [_fallback_gate(gate_names[0])] if gate_names else []
    resolved = [
        _gate_from_pack(pg)
        for name in gate_names
        if (pg := next((g for g in pack.manifest.gates if g.get("name") == name), None)) is not None
    ]
    if not resolved and gate_names:
        resolved.append(_fallback_gate(gate_names[0]))
    return resolved


def _load_existing_bite_keys(bites_path: Path) -> set[tuple[str, str]]:
    if not bites_path.is_file():
        return set()
    try:
        parsed = tomllib.loads(bites_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return set()
    raw_bites = parsed.get("bite")
    if not isinstance(raw_bites, list):
        return set()
    return {
        (str(item["gate"]), str(item["name"]))
        for item in raw_bites
        if isinstance(item, dict)
        and isinstance(item.get("gate"), str)
        and isinstance(item.get("name"), str)
    }


def _load_ratchet_toml(config_path: Path) -> dict[str, object]:
    try:
        text = config_path.read_text(encoding="utf-8")
        data = tomllib.loads(text)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        msg = f"cannot load {config_path}: {exc}"
        raise InstantFloorError(msg) from exc
    if not isinstance(data.get("project"), dict):
        msg = f"missing [project] table in {config_path}"
        raise InstantFloorError(msg)
    return data


def _collect_triggered(
    repo_dir: Path,
    selected: stack_packs.VerifiedPack | None,
    triggers: Sequence[str],
) -> list[tuple[str, list[str], list[str]]]:
    if triggers:
        return [
            (t_type, [], gate_names)
            for app_type in triggers
            for t_type, _globs, gate_names in (_resolve_explicit_trigger(app_type, selected),)
        ]
    files = _collect_repo_files(repo_dir)
    out: list[tuple[str, list[str], list[str]]] = []
    for app_type, globs, gate_names in _auto_scan_candidates(selected):
        matched = [path for path in files if gatelib.matches(path, globs)]
        if matched:
            out.append((app_type, matched, gate_names))
    return out


def _compute_safeguard_delta(
    triggered: Sequence[tuple[str, list[str], list[str]]],
    selected: stack_packs.VerifiedPack | None,
    *,
    existing_types: set[str],
    existing_gates: set[str],
) -> tuple[list[TriggerDelta], list[str], list[dict[str, object]]]:
    has_unit = "unit" in existing_gates
    matched_deltas: list[TriggerDelta] = []
    added_types: list[str] = []
    new_gates: list[dict[str, object]] = []
    for app_type, matched_files, gate_names in triggered:
        added_for_trigger: list[str] = []
        for gate in _resolve_trigger_gates(gate_names, selected):
            gate_name = str(gate["name"])
            if has_unit and gate_name == "test":
                continue
            if gate_name not in existing_gates:
                existing_gates.add(gate_name)
                added_for_trigger.append(gate_name)
                new_gates.append(gate)
        type_is_new = app_type not in existing_types
        if type_is_new:
            existing_types.add(app_type)
            added_types.append(app_type)
        if type_is_new or added_for_trigger:
            matched_deltas.append(
                TriggerDelta(
                    application_type=app_type,
                    matched_files=tuple(matched_files),
                    added_gates=tuple(added_for_trigger),
                )
            )
    return matched_deltas, added_types, new_gates


def _apply_safeguard_writes(
    config_path: Path,
    bites_path: Path,
    *,
    toml_text: str,
    bites_delta: str,
) -> tuple[Path, ...]:
    written: list[Path] = [_write_text(config_path, toml_text)]
    if bites_delta:
        existing_text = bites_path.read_text(encoding="utf-8") if bites_path.is_file() else ""
        updated_bites = (
            bites_delta
            if not existing_text.strip()
            else f"{existing_text.rstrip()}\n\n{bites_delta}"
        )
        written.append(_write_text(bites_path, updated_bites))
    return tuple(written)


def materialize_safeguards(
    repo_dir: Path,
    registry_dir: Path | None = None,
    *,
    pack_id: str | None = None,
    triggers: Sequence[str] = (),
    apply: bool = False,
) -> SafeguardResult:
    reg_dir = stack_packs.DEFAULT_REGISTRY_DIR if registry_dir is None else registry_dir
    config_path = repo_dir / CONFIG_FILENAME
    cfg = _load_ratchet_toml(config_path)
    _, selected = _select_pack(repo_dir, reg_dir, pack_id)
    triggered = _collect_triggered(repo_dir, selected, triggers)

    project = _project_table(cfg)
    app_types_list = _str_list(project, "application_types")
    raw_gates = cfg.get("gate")
    gates_list: list[dict[str, object]] = (
        [dict(g) for g in raw_gates if isinstance(g, dict)] if isinstance(raw_gates, list) else []
    )

    matched_deltas, added_types, new_gates = _compute_safeguard_delta(
        triggered,
        selected,
        existing_types=set(app_types_list),
        existing_gates={str(g["name"]) for g in gates_list},
    )

    bites_path = repo_dir / BITES_REGISTRY_REL
    new_bites = _materialize_bites(new_gates, selected, _load_existing_bite_keys(bites_path))
    bites_delta = _render_bites_toml(new_bites)

    project["application_types"] = [*app_types_list, *added_types]
    cfg["gate"] = [*gates_list, *new_gates]
    toml_text = _render_config_toml(cfg)

    applied = apply and bool(added_types or new_gates or new_bites)
    written = (
        _apply_safeguard_writes(
            config_path, bites_path, toml_text=toml_text, bites_delta=bites_delta
        )
        if applied
        else ()
    )

    return SafeguardResult(
        selected_pack=None if selected is None else selected.manifest.pack_id,
        matched_triggers=tuple(matched_deltas),
        added_application_types=tuple(added_types),
        added_gates=tuple(str(g["name"]) for g in new_gates),
        added_bites=tuple(b["name"] for b in new_bites),
        applied=applied,
        written_paths=written,
        toml=toml_text,
        bites_toml_delta=bites_delta,
    )


def _delegate_native(subcommand: str, options: argparse.Namespace) -> int | None:
    if options.offline:
        return None
    native = ratchet_bin.resolve_binary(allow_download=False)
    if native is None:
        return None
    reg_dir = stack_packs.DEFAULT_REGISTRY_DIR if options.registry is None else options.registry
    argv = [str(native), subcommand, "--repo", str(options.repo), "--registry", str(reg_dir)]
    if options.pack is not None:
        argv.extend(["--pack", options.pack])
    if subcommand == "safeguard":
        for trigger in options.trigger:
            argv.extend(["--trigger", trigger])
    if options.apply:
        argv.append("--apply")
    if subcommand == "adopt" and options.force:
        argv.append("--force")
    if options.json:
        argv.append("--json")
    return subprocess.run(argv, check=False).returncode


def _cmd_adopt(options: argparse.Namespace) -> int:
    delegated = _delegate_native("adopt", options)
    if delegated is not None:
        return delegated
    res = adopt_instant_floor(
        options.repo,
        options.registry,
        pack_id=options.pack,
        apply=options.apply,
        force=options.force,
    )
    if options.json:
        payload = {
            "detected_packs": list(res.detected_packs),
            "selected_pack": res.selected_pack,
            "fallback": res.fallback,
            "applied": res.applied,
            "line_count": len(res.toml.splitlines()),
            "application_types": list(res.application_types),
            "gates": list(res.gates),
            "written_paths": [str(p) for p in res.written_paths],
            "toml": res.toml,
        }
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    elif not res.applied:
        sys.stdout.write(res.toml)
    else:
        source = res.selected_pack or res.fallback or "stack-neutral"
        sys.stdout.write(
            f"adopted instant floor (pack={source}, gates={len(res.gates)}, "
            f"lines={len(res.toml.splitlines())})\n"
        )
        for path in res.written_paths:
            sys.stdout.write(f"wrote {path}\n")
    return 0


def _cmd_safeguard(options: argparse.Namespace) -> int:
    delegated = _delegate_native("safeguard", options)
    if delegated is not None:
        return delegated
    res = materialize_safeguards(
        options.repo,
        options.registry,
        pack_id=options.pack,
        triggers=options.trigger,
        apply=options.apply,
    )
    if options.json:
        payload = {
            "selected_pack": res.selected_pack,
            "applied": res.applied,
            "added_application_types": list(res.added_application_types),
            "added_gates": list(res.added_gates),
            "added_bites": list(res.added_bites),
            "matched_triggers": [
                {
                    "application_type": item.application_type,
                    "matched_files": list(item.matched_files),
                    "added_gates": list(item.added_gates),
                }
                for item in res.matched_triggers
            ],
            "written_paths": [str(p) for p in res.written_paths],
        }
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    elif not (res.added_application_types or res.added_gates or res.added_bites):
        sys.stdout.write("ratchet safeguard: up to date (0 new safeguards)\n")
    else:
        for item in res.matched_triggers:
            reason = ", ".join(item.matched_files) if item.matched_files else "explicit"
            sys.stdout.write(
                f"trigger {item.application_type} ({reason}) -> "
                f"gates: [{', '.join(item.added_gates)}]\n"
            )
        if res.applied:
            for path in res.written_paths:
                sys.stdout.write(f"wrote {path}\n")
        else:
            sys.stdout.write(
                f"dry-run: {len(res.added_application_types)} new type(s), "
                f"{len(res.added_gates)} new gate(s), {len(res.added_bites)} new bite(s) "
                "(pass --apply to materialize)\n"
            )
    return 0


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="instant_floor.py")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("adopt", "safeguard"):
        sub_parser = sub.add_parser(name)
        sub_parser.add_argument("--repo", type=Path, default=Path.cwd())
        sub_parser.add_argument("--registry", type=Path)
        sub_parser.add_argument("--pack")
        sub_parser.add_argument("--apply", action="store_true")
        sub_parser.add_argument("--json", action="store_true")
        sub_parser.add_argument("--offline", action="store_true")
        if name == "adopt":
            sub_parser.add_argument("--force", action="store_true")
        else:
            sub_parser.add_argument("--trigger", action="append", default=[])
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    options = _build_parser().parse_args(list(argv[1:]) if argv is not None else None)
    try:
        if options.command == "adopt":
            return _cmd_adopt(options)
        return _cmd_safeguard(options)
    except InstantFloorError as exc:
        sys.stderr.write(f"instant-floor: {exc}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
