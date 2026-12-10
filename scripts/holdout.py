#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path, PurePosixPath


@dataclass(frozen=True, slots=True)
class LockOptions:
    slug: str
    paths: list[str]
    prove_red_cmd: list[str] | None = None
    expect: str | None = None
    verdict_path: str | None = None


LOCK_REL = ".ratchet/holdout-lock.json"
LOCK_VERSION = 1
RED_EXCERPT_LIMIT = 1000
VERDICT_DIR = Path("docs/features")
DEFAULT_GLOSSARY = "GLOSSARY.md"
DEFAULT_ADR_DIR = "docs/adr"
EXCLUDED_NOTE = (
    "Implementation source files and work-in-progress drafts are excluded from the blind "
    "spec-test author context."
)
INTERFACE_SUFFIXES = frozenset(
    {
        ".pyi",
        ".d.ts",
        ".h",
        ".hpp",
        ".proto",
        ".graphql",
        ".wit",
        ".idl",
        ".sql",
        ".yaml",
        ".yml",
        ".json",
        ".md",
    }
)
PUBLIC_SIGNATURE = re.compile(
    r"^\s*(?:"
    r"export\s+(?:default\s+)?(?:async\s+)?(?:function|class|interface|type|const|enum)\b"
    r"|pub(?:\([^)]*\))?\s+(?:async\s+)?(?:fn|struct|enum|trait|type|const)\b"
    r"|(?:async\s+)?def\s+(?!_)[A-Za-z]\w*\s*\("
    r"|class\s+(?!_)[A-Za-z]\w*\b"
    r"|func\s+[A-Z]\w*\s*\("
    r"|(?:interface|type|trait|protocol)\s+[A-Za-z]\w*\b"
    r")"
)


def _utc_now() -> str:
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def _normalize_rel(raw: str, root: Path) -> str | None:
    cleaned = raw.strip().replace("\\", "/")
    if not cleaned:
        return None
    candidate = Path(cleaned)
    resolved_root = root.resolve()
    target = candidate.resolve() if candidate.is_absolute() else (resolved_root / cleaned).resolve()
    try:
        rel = target.relative_to(resolved_root).as_posix()
    except ValueError:
        return None
    return None if rel in {"", "."} else rel


def _sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _read_lock(root: Path) -> tuple[bool, dict[str, object] | None]:
    lock_file = root / LOCK_REL
    if not lock_file.is_file():
        return False, None
    try:
        parsed: object = json.loads(lock_file.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return True, None
    return True, parsed if isinstance(parsed, dict) else None


def _write_json_atomic(target: Path, payload: dict[str, object]) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=target.parent, prefix=".holdout-", suffix=".tmp")
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, indent=2, sort_keys=True)
            handle.write("\n")
        tmp_path.replace(target)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _run_red_proof(root: Path, cmd: list[str], expect: str | None) -> tuple[bool, str]:
    argv = shlex.split(cmd[0]) if len(cmd) == 1 else list(cmd)
    if not argv:
        return False, "red-proof command is empty"
    try:
        completed = subprocess.run(argv, cwd=root, capture_output=True, text=True, check=False)
    except OSError as error:
        return False, f"red-proof command could not run: {error}"
    combined = (
        completed.stdout
        + ("\n" if completed.stdout and completed.stderr else "")
        + completed.stderr
    ).strip()
    if completed.returncode == 0:
        return False, "holdout tests passed green before implementation; refusing to lock"
    if expect and not re.search(expect, combined):
        return False, f"red-proof output did not match expected pattern {expect!r}"
    return True, combined[:RED_EXCERPT_LIMIT]


def _update_verdict(
    root: Path, slug: str, *, holdouts: dict[str, object], verdict_arg: str | None
) -> str | None:
    if verdict_arg:
        rel = _normalize_rel(verdict_arg, root)
        if rel is None:
            return None
        target = root / rel
    else:
        feature_dir = root / VERDICT_DIR / slug
        if not feature_dir.is_dir():
            return None
        target = feature_dir / "verdict.json"
    existing: dict[str, object] = {}
    if target.is_file():
        try:
            loaded: object = json.loads(target.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            loaded = None
        if isinstance(loaded, dict):
            existing = loaded
    existing["holdouts"] = holdouts
    _write_json_atomic(target, existing)
    return target.relative_to(root.resolve()).as_posix()


def _lock_paths_and_digests(
    root: Path, raw_paths: list[str]
) -> tuple[list[str], dict[str, str], str | None]:
    normalized: list[str] = []
    seen: set[str] = set()
    for raw in raw_paths:
        rel = _normalize_rel(raw, root)
        if rel is None:
            return [], {}, f"holdout path escapes repository root: {raw}"
        if not (root / rel).is_file():
            return [], {}, f"holdout path does not exist: {rel}"
        if rel not in seen:
            seen.add(rel)
            normalized.append(rel)
    if not normalized:
        return [], {}, "at least one holdout path is required"
    ordered = sorted(normalized)
    digests = {rel: _sha256_file(root / rel) for rel in ordered}
    return ordered, digests, None


def lock_holdouts(root: Path, options: LockOptions) -> tuple[int, dict[str, object]]:
    clean_slug = options.slug.strip()
    if not clean_slug:
        return 1, {"ok": False, "error": "slug must be non-empty"}
    ordered, digests, path_error = _lock_paths_and_digests(root, options.paths)
    if path_error is not None:
        return 1, {"ok": False, "error": path_error}
    proved_red = False
    excerpt = ""
    if options.prove_red_cmd:
        ok, detail = _run_red_proof(root, options.prove_red_cmd, options.expect)
        if not ok:
            return 1, {"ok": False, "error": detail}
        proved_red = True
        excerpt = detail
    lock_data: dict[str, object] = {
        "version": LOCK_VERSION,
        "slug": clean_slug,
        "active": True,
        "paths": ordered,
        "digests": digests,
        "proved_red": proved_red,
        "red_output_excerpt": excerpt,
        "created_at": _utc_now(),
    }
    _write_json_atomic(root / LOCK_REL, lock_data)
    holdout_summary: dict[str, object] = {
        "slug": clean_slug,
        "paths": ordered,
        "digests": digests,
        "proved_red": proved_red,
    }
    recorded_verdict = _update_verdict(
        root.resolve(), clean_slug, holdouts=holdout_summary, verdict_arg=options.verdict_path
    )
    return 0, {
        "ok": True,
        "lock_path": LOCK_REL,
        "verdict_path": recorded_verdict,
        "lock": lock_data,
    }


def _check_digests(
    root: Path, lock_data: dict[str, object]
) -> tuple[list[dict[str, str]], list[dict[str, str]]]:
    raw_paths = lock_data.get("paths")
    raw_digests = lock_data.get("digests")
    paths = [p for p in raw_paths if isinstance(p, str)] if isinstance(raw_paths, list) else []
    digests = (
        {k: v for k, v in raw_digests.items() if isinstance(k, str) and isinstance(v, str)}
        if isinstance(raw_digests, dict)
        else {}
    )
    verified: list[dict[str, str]] = []
    mismatches: list[dict[str, str]] = []
    for rel in paths:
        expected = digests.get(rel, "")
        target = root / rel
        if not target.is_file():
            mismatches.append(
                {"path": rel, "status": "missing", "expected": expected, "actual": ""}
            )
            continue
        actual = _sha256_file(target)
        entry = {
            "path": rel,
            "status": "ok" if actual == expected else "modified",
            "expected": expected,
            "actual": actual,
        }
        if actual == expected:
            verified.append(entry)
        else:
            mismatches.append(entry)
    return verified, mismatches


def verify_holdouts(root: Path, *, slug: str | None = None) -> tuple[int, dict[str, object]]:
    exists, lock_data = _read_lock(root)
    if not exists or lock_data is None or lock_data.get("active") is not True:
        return 1, {"ok": False, "error": "no active holdout lock"}
    lock_slug = str(lock_data.get("slug") or "")
    if slug and lock_slug != slug:
        return 1, {"ok": False, "error": f"active holdout slug is {lock_slug!r}, not {slug!r}"}
    verified, mismatches = _check_digests(root, lock_data)
    ok = not mismatches
    return (0 if ok else 1), {
        "ok": ok,
        "slug": lock_slug,
        "proved_red": lock_data.get("proved_red") is True,
        "verified": verified,
        "mismatches": mismatches,
    }


def unlock_holdouts(
    root: Path, *, slug: str, dispute: str | None = None
) -> tuple[int, dict[str, object]]:
    exists, lock_data = _read_lock(root)
    if not exists or lock_data is None:
        return 1, {"ok": False, "error": "no holdout lock found"}
    lock_slug = str(lock_data.get("slug") or "")
    if lock_slug != slug:
        return 1, {"ok": False, "error": f"active holdout slug is {lock_slug!r}, not {slug!r}"}
    dispute_rel: str | None = None
    if dispute:
        dispute_rel = _normalize_rel(dispute, root)
        if dispute_rel is None or not (root / dispute_rel).is_file():
            return 1, {"ok": False, "error": f"dispute file does not exist: {dispute}"}
    updated = dict(lock_data)
    updated["active"] = False
    updated["unlocked_at"] = _utc_now()
    if dispute_rel is not None:
        updated["dispute"] = dispute_rel
    _write_json_atomic(root / LOCK_REL, updated)
    return 0, {"ok": True, "slug": lock_slug, "active": False, "dispute": dispute_rel}


def status_holdouts(root: Path) -> tuple[int, dict[str, object]]:
    exists, lock_data = _read_lock(root)
    if not exists:
        return 0, {
            "lock_exists": False,
            "active": False,
            "slug": "",
            "verified": [],
            "mismatches": [],
        }
    if lock_data is None:
        return 1, {"lock_exists": True, "active": False, "error": "malformed holdout lock"}
    active = lock_data.get("active") is True
    verified, mismatches = _check_digests(root, lock_data)
    code = 1 if active and mismatches else 0
    return code, {
        "lock_exists": True,
        "active": active,
        "slug": str(lock_data.get("slug") or ""),
        "proved_red": lock_data.get("proved_red") is True,
        "verified": verified,
        "mismatches": mismatches,
    }


def _extract_interface(root: Path, rel: str) -> dict[str, str]:
    text = (root / rel).read_text(encoding="utf-8", errors="replace")
    suffix = PurePosixPath(rel).suffix.lower()
    if rel.endswith(".d.ts") or suffix in INTERFACE_SUFFIXES:
        return {"path": rel, "mode": "verbatim", "content": text}
    signatures = [line for line in text.splitlines() if PUBLIC_SIGNATURE.match(line)]
    return {"path": rel, "mode": "signatures", "content": "\n".join(signatures)}


def _read_optional_file(
    root: Path, explicit: str | None, default_rel: str
) -> tuple[dict[str, str] | None, str | None]:
    if explicit is not None:
        rel = _normalize_rel(explicit, root)
        if rel is None or not (root / rel).is_file():
            return None, f"file does not exist: {explicit}"
        return {
            "path": rel,
            "content": (root / rel).read_text(encoding="utf-8", errors="replace"),
        }, None
    default_path = root / default_rel
    if not default_path.is_file():
        return None, None
    return {
        "path": default_rel,
        "content": default_path.read_text(encoding="utf-8", errors="replace"),
    }, None


def _read_adrs(root: Path, explicit: str | None) -> tuple[list[dict[str, str]], str | None]:
    if explicit is not None:
        rel = _normalize_rel(explicit, root)
        if rel is None or not (root / rel).is_dir():
            return [], f"ADR directory does not exist: {explicit}"
        adr_dir = root / rel
    else:
        adr_dir = root / DEFAULT_ADR_DIR
        if not adr_dir.is_dir():
            return [], None
    resolved_root = root.resolve()
    items = [
        {
            "path": item.resolve().relative_to(resolved_root).as_posix(),
            "content": item.read_text(encoding="utf-8", errors="replace"),
        }
        for item in sorted(adr_dir.glob("*.md"))
        if item.is_file()
    ]
    return items, None


def build_context(
    root: Path,
    *,
    ticket: str,
    glossary: str | None = None,
    adr_dir: str | None = None,
    interfaces: list[str] | None = None,
) -> tuple[int, dict[str, object]]:
    ticket_rel = _normalize_rel(ticket, root)
    if ticket_rel is None or not (root / ticket_rel).is_file():
        return 1, {"ok": False, "error": f"ticket does not exist: {ticket}"}
    glossary_doc, glossary_err = _read_optional_file(root, glossary, DEFAULT_GLOSSARY)
    if glossary_err is not None:
        return 1, {"ok": False, "error": glossary_err}
    adr_docs, adr_err = _read_adrs(root, adr_dir)
    if adr_err is not None:
        return 1, {"ok": False, "error": adr_err}
    interface_docs: list[dict[str, str]] = []
    for raw in interfaces or []:
        rel = _normalize_rel(raw, root)
        if rel is None or not (root / rel).is_file():
            return 1, {"ok": False, "error": f"interface file does not exist: {raw}"}
        if rel.startswith(".scratch/"):
            return 1, {"ok": False, "error": f"draft path excluded from blind context: {rel}"}
        interface_docs.append(_extract_interface(root, rel))
    return 0, {
        "ok": True,
        "blind": True,
        "excluded_note": EXCLUDED_NOTE,
        "ticket": {
            "path": ticket_rel,
            "content": (root / ticket_rel).read_text(encoding="utf-8", errors="replace"),
        },
        "glossary": glossary_doc,
        "adrs": adr_docs,
        "interfaces": interface_docs,
    }


def _render_context_markdown(payload: dict[str, object]) -> str:
    ticket = payload["ticket"]
    if not isinstance(ticket, dict):
        return ""
    parts = [
        "# Blind Spec-Test Author Context",
        "",
        str(payload["excluded_note"]),
        "",
        f"## Ticket ({ticket['path']})",
        "",
        str(ticket["content"]).rstrip(),
    ]
    glossary = payload.get("glossary")
    if isinstance(glossary, dict):
        parts.extend(
            ["", f"## Glossary ({glossary['path']})", "", str(glossary["content"]).rstrip()]
        )
    adrs = payload.get("adrs")
    if isinstance(adrs, list) and adrs:
        parts.append("")
        parts.append("## ADRs")
        for doc in adrs:
            parts.extend(["", f"### {doc['path']}", "", str(doc["content"]).rstrip()])
    interfaces = payload.get("interfaces")
    if isinstance(interfaces, list) and interfaces:
        parts.append("")
        parts.append("## Public Interfaces")
        for doc in interfaces:
            parts.extend(
                ["", f"### {doc['path']} ({doc['mode']})", "", str(doc["content"]).rstrip()]
            )
    return "\n".join(parts) + "\n"


def _print_result(command: str, code: int, payload: dict[str, object], *, as_json: bool) -> int:
    if as_json:
        print(json.dumps(payload, indent=2, sort_keys=True))
        return code
    if code != 0 and "error" in payload:
        print(f"holdout: {payload['error']}", file=sys.stderr)
        return code
    if command == "context":
        print(_render_context_markdown(payload), end="")
        return code
    if command == "lock":
        lock = payload["lock"]
        if isinstance(lock, dict):
            paths = lock.get("paths")
            count = len(paths) if isinstance(paths, list) else 0
            print(
                f"holdout: locked {count} file(s) for {lock['slug']} "
                f"(proved_red={lock['proved_red']}) in {LOCK_REL}"
            )
        return code
    if command == "unlock":
        print(f"holdout: unlocked {payload['slug']} in {LOCK_REL}")
        return code
    return _print_verification(command, code, payload)


def _print_verification(command: str, code: int, payload: dict[str, object]) -> int:
    if command == "status" and not payload.get("lock_exists"):
        print("holdout: inactive (no lockfile)")
        return code
    verified = payload.get("verified")
    mismatches = payload.get("mismatches")
    v_list = verified if isinstance(verified, list) else []
    m_list = mismatches if isinstance(mismatches, list) else []
    state = "active" if payload.get("active", True) else "inactive"
    slug = payload.get("slug", "")
    print(f"holdout: {state} slug={slug} verified={len(v_list)} mismatches={len(m_list)}")
    for item in m_list:
        print(f"holdout: {item['status']}: {item['path']}", file=sys.stderr)
    return code


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="holdout.py")
    sub = parser.add_subparsers(dest="command", required=True)

    lock_cmd = sub.add_parser("lock")
    lock_cmd.add_argument("--slug", required=True)
    lock_cmd.add_argument("--paths", nargs="+", required=True)
    lock_cmd.add_argument("--prove-red-cmd", nargs="+", default=None)
    lock_cmd.add_argument("--expect", default=None)
    lock_cmd.add_argument("--verdict", default=None)
    lock_cmd.add_argument("--root", type=Path, default=Path())
    lock_cmd.add_argument("--json", action="store_true")

    verify_cmd = sub.add_parser("verify")
    verify_cmd.add_argument("--slug", default=None)
    verify_cmd.add_argument("--root", type=Path, default=Path())
    verify_cmd.add_argument("--json", action="store_true")

    unlock_cmd = sub.add_parser("unlock")
    unlock_cmd.add_argument("--slug", required=True)
    unlock_cmd.add_argument("--dispute", default=None)
    unlock_cmd.add_argument("--root", type=Path, default=Path())
    unlock_cmd.add_argument("--json", action="store_true")

    status_cmd = sub.add_parser("status")
    status_cmd.add_argument("--root", type=Path, default=Path())
    status_cmd.add_argument("--json", action="store_true")

    context_cmd = sub.add_parser("context")
    context_cmd.add_argument("--ticket", required=True)
    context_cmd.add_argument("--glossary", default=None)
    context_cmd.add_argument("--adr-dir", default=None)
    context_cmd.add_argument("--interfaces", nargs="*", default=[])
    context_cmd.add_argument("--root", type=Path, default=Path())
    context_cmd.add_argument("--json", action="store_true")

    return parser


LOCK_FLAGS = frozenset(
    {"--slug", "--paths", "--expect", "--verdict", "--root", "--json", "-h", "--help"}
)


def _extract_prove_red_cmd(args: list[str]) -> tuple[list[str], list[str] | None]:
    if "--prove-red-cmd" not in args:
        return args, None
    idx = args.index("--prove-red-cmd")
    end = idx + 1
    while end < len(args) and args[end] not in LOCK_FLAGS:
        end += 1
    return args[:idx] + args[end:], args[idx + 1 : end]


def main(argv: list[str]) -> int:
    raw_args = argv[1:]
    prove_red_cmd: list[str] | None = None
    if raw_args and raw_args[0] == "lock":
        raw_args, prove_red_cmd = _extract_prove_red_cmd(raw_args)
    options = build_parser().parse_args(raw_args)
    root = options.root.resolve()
    if options.command == "lock":
        code, payload = lock_holdouts(
            root,
            LockOptions(
                slug=options.slug,
                paths=options.paths,
                prove_red_cmd=prove_red_cmd if prove_red_cmd is not None else options.prove_red_cmd,
                expect=options.expect,
                verdict_path=options.verdict,
            ),
        )
    elif options.command == "verify":
        code, payload = verify_holdouts(root, slug=options.slug)
    elif options.command == "unlock":
        code, payload = unlock_holdouts(root, slug=options.slug, dispute=options.dispute)
    elif options.command == "status":
        code, payload = status_holdouts(root)
    else:
        code, payload = build_context(
            root,
            ticket=options.ticket,
            glossary=options.glossary,
            adr_dir=options.adr_dir,
            interfaces=options.interfaces,
        )
    return _print_result(options.command, code, payload, as_json=options.json)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
