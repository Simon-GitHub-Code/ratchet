#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

import architecture
import coverage_groups
import gatelib
import markdown_text

MANIFEST_REL = Path("guards/manifest.toml")
RATCHET_TOML_REL = Path("ratchet.toml")
BROAD_PATTERNS = frozenset({"*", "**", "**/*", "."})
SOURCE_SUFFIXES = frozenset(
    {
        ".py",
        ".pyi",
        ".rs",
        ".ts",
        ".tsx",
        ".mts",
        ".cts",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        ".go",
        ".c",
        ".cc",
        ".cpp",
        ".cxx",
        ".h",
        ".hpp",
        ".cs",
        ".kt",
        ".kts",
        ".swift",
        ".scala",
        ".ex",
        ".exs",
        ".zig",
        ".php",
        ".lua",
    }
)
DEFAULT_TEST_PATTERNS = (
    "tests/**",
    "test/**",
    "**/tests/**",
    "**/__tests__/**",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/test_*.*",
)
NON_PRODUCT_PATTERNS = (
    ".github/**",
    ".claude/**",
    ".gemini/**",
    ".codex/**",
    ".grok/**",
    ".opencode/**",
    ".pi/**",
    ".agents/**",
    ".scratch/**",
    ".ratchet/**",
    "guards/**",
    "quality/**",
    "docs/**",
    "formal/**",
    "evals/**",
)


@dataclass(frozen=True, slots=True)
class UniverseGroup:
    name: str
    patterns: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class UniverseExclusion:
    pattern: str
    reason: str
    source: str


@dataclass(slots=True)
class Declarations:
    groups: list[UniverseGroup] = field(default_factory=list)
    exclusions: list[UniverseExclusion] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)


def _read_toml(path: Path) -> tuple[dict[str, object] | None, str | None]:
    if not path.is_file():
        return None, None
    try:
        parsed = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        return None, f"{path.name}: {error}"
    return parsed, None


def _string_list(value: object) -> list[str]:
    if isinstance(value, str) and value.strip():
        return [value.strip()]
    if isinstance(value, list):
        return [item.strip() for item in value if isinstance(item, str) and item.strip()]
    return []


def _parse_exclusions(
    entries: object, *, source: str, errors: list[str]
) -> list[UniverseExclusion]:
    if not isinstance(entries, list):
        errors.append(f"{source}: exclusions must be a list of tables with path and reason")
        return []
    found: list[UniverseExclusion] = []
    for item in entries:
        if not isinstance(item, dict):
            errors.append(f"{source}: exclusion entry must specify path and reason")
            continue
        raw_pat = item.get("path") if "path" in item else item.get("pattern")
        raw_reason = item.get("reason")
        pattern = raw_pat.strip() if isinstance(raw_pat, str) else ""
        reason = raw_reason.strip() if isinstance(raw_reason, str) else ""
        if not pattern or pattern in BROAD_PATTERNS:
            errors.append(f"{source}: invalid or overly broad exclusion pattern {raw_pat!r}")
            continue
        if not reason:
            errors.append(f"{source}: exclusion {pattern!r} requires a non-empty reason")
            continue
        found.append(UniverseExclusion(pattern=pattern, reason=reason, source=source))
    return found


def _parse_universe_table(table: object, *, source: str, decl: Declarations) -> None:
    if not isinstance(table, dict):
        return
    direct = _string_list(table.get("paths"))
    if direct:
        decl.groups.append(UniverseGroup(f"{source}:universe", tuple(direct)))
    subgroups = table.get("group")
    if isinstance(subgroups, list):
        for idx, entry in enumerate(subgroups):
            if not isinstance(entry, dict):
                continue
            name = str(entry.get("name") or f"group-{idx + 1}").strip()
            patterns = _string_list(entry.get("paths"))
            if patterns:
                decl.groups.append(UniverseGroup(f"{source}:universe.{name}", tuple(patterns)))
    for key in ("excluded", "exclude_paths"):
        if key in table:
            decl.exclusions.extend(
                _parse_exclusions(table[key], source=f"{source}.{key}", errors=decl.errors)
            )


def _load_ratchet_parts(arch: object, decl: Declarations) -> None:
    if not isinstance(arch, dict):
        return
    parts = arch.get("part")
    if not isinstance(parts, list):
        return
    for idx, part in enumerate(parts):
        if not isinstance(part, dict):
            continue
        name = str(part.get("name") or f"part-{idx + 1}").strip()
        raw = part["paths"] if "paths" in part else part.get("path")
        patterns = _string_list(raw)
        if patterns:
            decl.groups.append(UniverseGroup(f"ratchet.toml:architecture.{name}", tuple(patterns)))


def _load_ratchet_coverage(cov: object, decl: Declarations) -> None:
    if not isinstance(cov, dict):
        return
    for name, entry in cov.items():
        if isinstance(entry, dict):
            patterns = _string_list(entry.get("paths"))
            if patterns:
                decl.groups.append(UniverseGroup(f"ratchet.toml:coverage.{name}", tuple(patterns)))


def _load_ratchet_toml(root: Path, decl: Declarations) -> None:
    doc, err = _read_toml(root / RATCHET_TOML_REL)
    if err is not None:
        decl.errors.append(err)
        return
    if doc is None:
        return
    _load_ratchet_parts(doc.get("architecture"), decl)
    _load_ratchet_coverage(doc.get("coverage"), decl)
    _parse_universe_table(doc.get("universe"), source="ratchet.toml", decl=decl)


def _binding_test_patterns(binding_text: str | None) -> list[str]:
    if not binding_text:
        return []
    body = markdown_text.section(binding_text, "## Test paths")
    bullets = markdown_text.bullets(body)
    patterns: list[str] = []
    for key in ("Tests", "Generated"):
        value = bullets.get(key, "").strip()
        if value and not value.startswith("none:"):
            patterns.extend(markdown_text.ticked(value))
    return patterns


def collect_declarations(
    root: Path,
) -> tuple[list[UniverseGroup], list[UniverseExclusion], list[str], list[str]]:
    decl = Declarations()

    manifest_doc, manifest_err = _read_toml(root / MANIFEST_REL)
    if manifest_err is not None:
        decl.errors.append(manifest_err)
    elif manifest_doc is not None:
        _parse_universe_table(
            manifest_doc.get("universe"), source="guards/manifest.toml", decl=decl
        )

    thresholds_doc, thresholds_err = _read_toml(root / gatelib.THRESHOLDS)
    if thresholds_err is not None:
        decl.errors.append(thresholds_err)
    elif thresholds_doc is not None:
        decl.groups.extend(
            UniverseGroup(f"thresholds:{group.key}", tuple(group.paths))
            for group in coverage_groups.groups(thresholds_doc)
            if group.paths
        )

    binding_path = root / gatelib.BINDING
    binding_text = binding_path.read_text(encoding="utf-8") if binding_path.is_file() else None
    decl.groups.extend(
        UniverseGroup(f"binding:{part_name}", globs)
        for part_name, globs in architecture.part_paths(binding_text)
    )

    _load_ratchet_toml(root, decl)
    return decl.groups, decl.exclusions, _binding_test_patterns(binding_text), decl.errors


def _tracked_files(root: Path) -> list[str] | None:
    listed = gatelib.git_strict(root, "ls-files", "-z")
    if listed is None:
        return None
    return sorted(path for path in listed.split("\0") if path)


def _is_product_source(path: str, test_patterns: list[str]) -> bool:
    if PurePosixPath(path).suffix.lower() not in SOURCE_SUFFIXES:
        return False
    if gatelib.matches(path, list(NON_PRODUCT_PATTERNS)):
        return False
    return not gatelib.matches(path, [*DEFAULT_TEST_PATTERNS, *test_patterns])


@dataclass(frozen=True, slots=True)
class AuditReport:
    ok: bool
    product_files: int = 0
    accounted: tuple[dict[str, str], ...] = ()
    excluded: tuple[dict[str, str], ...] = ()
    unaccounted: tuple[str, ...] = ()
    errors: tuple[str, ...] = ()
    error: str | None = None

    def to_dict(self) -> dict[str, object]:
        if self.error is not None:
            return {"ok": False, "error": self.error}
        return {
            "ok": self.ok,
            "product_files": self.product_files,
            "accounted": list(self.accounted),
            "excluded": list(self.excluded),
            "unaccounted": list(self.unaccounted),
            "errors": list(self.errors),
        }


def audit_universe(root: Path) -> tuple[int, AuditReport]:
    tracked = _tracked_files(root)
    if tracked is None:
        return 2, AuditReport(ok=False, error="not a git repository")
    groups, exclusions, test_patterns, errors = collect_declarations(root)
    product_files = [path for path in tracked if _is_product_source(path, test_patterns)]
    accounted: list[dict[str, str]] = []
    excluded: list[dict[str, str]] = []
    unaccounted: list[str] = []
    for path in product_files:
        matched_group = next((g for g in groups if gatelib.matches(path, list(g.patterns))), None)
        if matched_group is not None:
            accounted.append({"path": path, "group": matched_group.name})
            continue
        matched_excl = next((e for e in exclusions if gatelib.matches(path, [e.pattern])), None)
        if matched_excl is not None:
            excluded.append(
                {"path": path, "reason": matched_excl.reason, "source": matched_excl.source}
            )
            continue
        unaccounted.append(path)
    ok = not errors and not unaccounted
    return (0 if ok else 1), AuditReport(
        ok=ok,
        product_files=len(product_files),
        accounted=tuple(accounted),
        excluded=tuple(excluded),
        unaccounted=tuple(unaccounted),
        errors=tuple(errors),
    )


def _print_report(code: int, report: AuditReport, *, as_json: bool) -> int:
    if as_json:
        print(json.dumps(report.to_dict(), indent=2, sort_keys=True))
        return code
    if report.error is not None:
        print(f"universe: {report.error}", file=sys.stderr)
        return code
    for error in report.errors:
        print(f"universe: config error: {error}", file=sys.stderr)
    for path in report.unaccounted:
        print(f"universe: unaccounted product file: {path}", file=sys.stderr)
    if code == 0:
        print(
            f"universe: ok ({report.product_files} product file(s): "
            f"{len(report.accounted)} accounted, {len(report.excluded)} excluded)"
        )
    return code


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="universe.py")
    parser.add_argument("--root", type=Path, default=Path())
    parser.add_argument("--json", action="store_true")
    return parser


def main(argv: list[str]) -> int:
    options = build_parser().parse_args(argv[1:])
    code, report = audit_universe(options.root.resolve())
    return _print_report(code, report, as_json=options.json)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
