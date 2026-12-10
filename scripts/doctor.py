#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import companions
import gatelib
import plugin_pin

if TYPE_CHECKING:
    from collections.abc import Sequence

Status = Literal["pass", "warn", "fail"]
PLUGIN_ROOT = Path(__file__).resolve().parents[1]
VERSIONS_ENV = "RATCHET_VERSIONS_DIR"
VERSIONS_REL = Path(".ratchet/versions")
VERSION_FILE = Path(".ratchet/version")
SAFE_VERSION = re.compile(r"^[0-9A-Za-z._-]+$")
CACHE_SKIP = frozenset({".git", "__pycache__", ".in_use", ".orphaned_at"})
CI_WATCH_STATE = "ratchet-ci-watch.json"
CI_WATCH_TTL = 7200.0
DEFAULT_HOOK_WARN_MS = 250.0
DEFAULT_HOOK_TIMEOUT = 5.0
DEFAULT_STALE_LOCK_SECONDS = 3600.0


@dataclass(frozen=True, slots=True)
class CheckResult:
    name: str
    status: Status
    summary: str
    details: tuple[str, ...] = ()
    action: str = ""

    def as_dict(self) -> dict[str, object]:
        return {
            "name": self.name,
            "status": self.status,
            "summary": self.summary,
            "details": list(self.details),
            "action": self.action,
        }


def versions_dir(override: Path | None = None, *, home: Path | None = None) -> Path:
    if override is not None:
        return override
    configured = os.environ.get(VERSIONS_ENV, "").strip()
    if configured:
        return Path(configured)
    return (home or Path.home()) / VERSIONS_REL


def safe_version(value: str | None) -> str | None:
    if value is None or value in (".", "..") or not SAFE_VERSION.fullmatch(value):
        return None
    return value


def pinned_version(root: Path) -> tuple[plugin_pin.Pin | None, str | None]:
    pin = plugin_pin.pinned(gatelib.read_text(root / gatelib.BINDING))
    raw_file = gatelib.read_text(root / VERSION_FILE)
    file_ver = safe_version(raw_file.strip()) if raw_file else None
    if pin is not None:
        return pin, safe_version(pin.version) or file_ver
    return None, file_ver


def _is_real_dir(path: Path) -> bool:
    return path.is_dir() and not path.is_symlink()


def _matches_pin(candidate: Path, pin: plugin_pin.Pin | None, version: str) -> bool:
    if not _is_real_dir(candidate):
        return False
    if pin is not None and pin.tree is not None:
        return plugin_pin.copy_tree_id(candidate) == pin.tree
    return plugin_pin.version_of(candidate) == version


def _harness_candidates(version: str, *, home: Path | None = None) -> list[Path]:
    base = home or Path.home()
    return [
        base / ".claude/plugins/cache/ratchet/ratchet" / version,
        base / ".codex/plugins/cache/ratchet/ratchet" / version,
        base / ".gemini/config/plugins/ratchet",
    ]


def _stage_copy(source: Path, base: Path, target: Path) -> None:
    base.mkdir(parents=True, exist_ok=True)
    staging = base / f".staging-{os.getpid()}-{secrets.token_hex(4)}"

    def ignore(_directory: str, names: list[str]) -> set[str]:
        return {name for name in names if name in CACHE_SKIP}

    try:
        shutil.copytree(source, staging, symlinks=True, ignore=ignore)
        if target.exists() and not target.is_symlink():
            shutil.rmtree(target)
        staging.rename(target)
    except OSError:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def check_pin_cache(
    root: Path,
    plugin: Path,
    *,
    versions: Path | None = None,
    home: Path | None = None,
) -> CheckResult:
    pin, version = pinned_version(root)
    if version is None:
        return CheckResult("pin-cache", "pass", "no plugin pin declared")
    base = versions_dir(versions, home=home)
    cached = base / version
    if _matches_pin(cached, pin, version):
        return CheckResult("pin-cache", "pass", f"cached release {version} verified at {cached}")
    if _matches_pin(plugin, pin, version):
        return CheckResult(
            "pin-cache",
            "warn",
            f"pin cache missing or stale for {version}; active plugin matches",
            (f"expected cache: {cached}",),
            f"python3 -E -s {plugin / 'scripts/doctor.py'} --root {root} --repair-pins",
        )
    detail = (
        f"cached copy at {cached} does not match pinned tree"
        if cached.exists()
        else f"no cached copy at {cached}"
    )
    return CheckResult(
        "pin-cache",
        "fail",
        f"pin cache broken for {version}",
        (detail,),
        (
            f"{plugin_pin.upgrade_command(plugin)}"
            f" (or install Ratchet {version} and run --repair-pins)"
        ),
    )


def repair_pin_cache(
    root: Path,
    plugin: Path,
    *,
    versions: Path | None = None,
    home: Path | None = None,
) -> CheckResult:
    pin, version = pinned_version(root)
    if version is None:
        return CheckResult("pin-cache-repair", "pass", "no plugin pin declared; nothing to repair")
    base = versions_dir(versions, home=home)
    if base.is_symlink():
        return CheckResult(
            "pin-cache-repair",
            "fail",
            f"versions directory {base} is a symlink; refusing to write",
            action=f"replace {base} with a regular directory",
        )
    target = base / version
    if _matches_pin(target, pin, version):
        return CheckResult("pin-cache-repair", "pass", f"pin cache {version} already healthy")
    sources = [plugin, *_harness_candidates(version, home=home)]
    match = next((src for src in sources if _matches_pin(src, pin, version)), None)
    if match is None:
        return CheckResult(
            "pin-cache-repair",
            "fail",
            f"no local copy matches pinned release {version}",
            (f"checked active plugin {plugin} and harness caches",),
            plugin_pin.upgrade_command(plugin),
        )
    try:
        _stage_copy(match, base, target)
    except OSError as error:
        return CheckResult(
            "pin-cache-repair",
            "fail",
            f"failed to write pin cache {target}: {error}",
            action=f"check permissions on {base}",
        )
    return CheckResult(
        "pin-cache-repair",
        "pass",
        f"repaired pin cache for {version}",
        (f"copied from {match} -> {target}",),
    )


def prune_pin_cache(
    root: Path,
    plugin: Path,
    *,
    versions: Path | None = None,
    home: Path | None = None,
    keep: Sequence[str] = (),
) -> CheckResult:
    base = versions_dir(versions, home=home)
    if not _is_real_dir(base):
        return CheckResult("pin-cache-prune", "pass", f"no pin cache directory at {base}")
    _, pinned = pinned_version(root)
    active = safe_version(plugin_pin.version_of(plugin))
    retained = {v for v in (pinned, active, *keep) if v}
    removed: list[str] = []
    for child in sorted(base.iterdir()):
        if not _is_real_dir(child):
            continue
        if child.name.startswith(".staging-") or child.name not in retained:
            shutil.rmtree(child, ignore_errors=True)
            removed.append(child.name)
    if not removed:
        return CheckResult("pin-cache-prune", "pass", "no stale pin caches to prune")
    return CheckResult(
        "pin-cache-prune",
        "pass",
        f"pruned {len(removed)} stale pin cache(s)",
        tuple(f"removed: {base / name}" for name in removed),
    )


def probe_hook(
    script: Path,
    payload: dict[str, object],
    *,
    timeout: float = DEFAULT_HOOK_TIMEOUT,
) -> tuple[bool, float, str]:
    start = time.perf_counter()
    try:
        done = subprocess.run(
            [sys.executable, "-E", "-s", "-B", str(script)],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            check=False,
            timeout=timeout,
        )
    except (OSError, subprocess.SubprocessError) as error:
        elapsed = (time.perf_counter() - start) * 1000.0
        return False, elapsed, f"{script.name}: {error}"
    elapsed = (time.perf_counter() - start) * 1000.0
    if done.returncode != 0:
        err = (done.stderr or done.stdout).strip().splitlines()
        snippet = err[0] if err else f"exit {done.returncode}"
        return False, elapsed, f"{script.name}: {snippet}"
    return True, elapsed, f"{script.name}: {elapsed:.1f}ms"


def check_hook_latency(
    root: Path,
    plugin: Path,
    *,
    warn_ms: float = DEFAULT_HOOK_WARN_MS,
    timeout: float = DEFAULT_HOOK_TIMEOUT,
) -> CheckResult:
    probes: tuple[tuple[Path, dict[str, object]], ...] = (
        (
            plugin / "hooks/guard.py",
            {
                "tool_name": "Read",
                "tool_input": {"file_path": str(root / "README.md")},
                "cwd": str(root),
            },
        ),
        (
            plugin / "hooks/ci_watch.py",
            {
                "hook_event_name": "PostToolUse",
                "tool_name": "Read",
                "cwd": str(root),
            },
        ),
    )
    details: list[str] = []
    failures: list[str] = []
    max_ms = 0.0
    for script, payload in probes:
        if not script.is_file():
            failures.append(f"missing hook script: {script}")
            continue
        ok, elapsed, detail = probe_hook(script, payload, timeout=timeout)
        max_ms = max(max_ms, elapsed)
        details.append(detail)
        if not ok:
            failures.append(detail)
    if failures:
        return CheckResult(
            "hook-latency",
            "fail",
            f"{len(failures)} hook probe(s) failed",
            tuple(failures),
            "inspect python3 runtime and plugin hook files",
        )
    if max_ms > warn_ms:
        return CheckResult(
            "hook-latency",
            "warn",
            f"slow hook probe (max {max_ms:.1f}ms > {warn_ms:.0f}ms)",
            tuple(details),
            "check system load, PATH shims, or global git config",
        )
    return CheckResult("hook-latency", "pass", ", ".join(details), tuple(details))


def _companion_config_details(cfg: companions.CompanionConfig) -> list[str]:
    details: list[str] = []
    if cfg.user_config is not None:
        details.append(f"user config: {cfg.user_config}")
    if cfg.repo_config is not None:
        details.append(f"repo config: {cfg.repo_config}")
    if cfg.preamble_lines:
        details.append(f"worker preamble: {len(cfg.preamble_lines)} line(s)")
    if cfg.roles:
        active = ", ".join(
            f"{role}={','.join(skills)}" for role, skills in sorted(cfg.roles.items())
        )
        details.append(f"role hooks: {active}")
    return details


def check_companions(root: Path, *, home: Path | None = None) -> CheckResult:
    installed = sorted(companions.installed_plugins(home=home))
    discovered = companions.discover_plugins(home=home)
    detected = sorted(set(installed) | set(discovered))
    problems = companions.check_all(home=home, root=root)
    cfg = companions.resolve_config(root=root, home=home)
    advisories = [f"advisory: {note}" for note in cfg.warnings]
    details = [*problems, *_companion_config_details(cfg), *advisories]
    if problems:
        return CheckResult(
            "companions",
            "warn",
            f"{len(problems)} companion drift/health issue(s)",
            tuple(details),
            f"python3 -E -s {PLUGIN_ROOT / 'scripts/companions.py'} --check --root {root}",
        )
    if advisories:
        target = cfg.user_config if cfg.user_config is not None else cfg.repo_config
        return CheckResult(
            "companions",
            "warn",
            f"{len(advisories)} companion config advisory note(s)",
            tuple(details),
            f"update {target}",
        )
    action = ""
    if discovered and cfg.user_config is None:
        snippet = companions.discover_snippet(home=home)
        details.append(f"opt-in ~/.ratchet/config.toml snippet:\n{snippet.rstrip()}")
        action = f"python3 -E -s {PLUGIN_ROOT / 'scripts/companions.py'} --discover"
    if detected or cfg.user_config is not None or cfg.repo_config is not None:
        label = ", ".join(detected) if detected else "configured"
        return CheckResult("companions", "pass", f"healthy ({label})", tuple(details), action)
    return CheckResult("companions", "pass", "standalone (no optional companions installed)")


def _inspect_ci_watch(state_path: Path, now: float) -> tuple[bool, list[str], int, int]:
    if not state_path.is_file():
        return True, [], 0, 0
    try:
        raw: object = json.loads(state_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        return False, [f"{state_path}: unreadable JSON ({error})"], 0, 0
    watches = raw.get("watches") if isinstance(raw, dict) else None
    if not isinstance(watches, dict):
        return False, [f"{state_path}: missing 'watches' mapping"], 0, 0
    active = 0
    expired = 0
    for item in watches.values():
        created = item.get("created_at") if isinstance(item, dict) else None
        if isinstance(created, (int, float)) and not isinstance(created, bool):
            if now - float(created) > CI_WATCH_TTL:
                expired += 1
            else:
                active += 1
        else:
            expired += 1
    return True, [], active, expired


def _stale_locks(directories: Sequence[Path], *, now: float, stale_after: float) -> list[str]:
    found: list[str] = []
    for folder in directories:
        if not folder.is_dir():
            continue
        for entry in sorted(folder.glob("*.lock")):
            if not entry.is_file() or entry.is_symlink():
                continue
            age = now - entry.stat().st_mtime
            if age >= stale_after:
                found.append(f"stale lock ({age:.0f}s old): {entry}")
    return found


def check_ci_watch_and_locks(
    root: Path,
    *,
    stale_lock_seconds: float = DEFAULT_STALE_LOCK_SECONDS,
    now: float | None = None,
) -> CheckResult:
    current_time = time.time() if now is None else now
    common_raw = gatelib.git(root, "rev-parse", "--path-format=absolute", "--git-common-dir")
    if common_raw is None:
        return CheckResult("ci-watch", "pass", "not a git repository")
    common = Path(common_raw)
    state_path = common / CI_WATCH_STATE
    valid, errors, active, expired = _inspect_ci_watch(state_path, current_time)
    if not valid:
        return CheckResult(
            "ci-watch",
            "fail",
            "corrupt ci-watch state",
            tuple(errors),
            f"remove or reset {state_path}",
        )
    stale = _stale_locks(
        [common, root / ".ratchet"],
        now=current_time,
        stale_after=stale_lock_seconds,
    )
    notes: list[str] = []
    if expired:
        notes.append(f"{expired} expired ci-watch entry(ies) in {state_path}")
    notes.extend(stale)
    if notes:
        return CheckResult(
            "ci-watch",
            "warn",
            f"{active} active watch(es), {len(notes)} stale state item(s)",
            tuple(notes),
            "remove stale lockfiles when no drain or CI watch process is active",
        )
    return CheckResult("ci-watch", "pass", f"{active} active watch(es), no stale locks")


def _is_under_temp(path: Path, temp_roots: Sequence[Path]) -> bool:
    resolved = path.resolve(strict=False)
    for base in temp_roots:
        base_resolved = base.resolve(strict=False)
        if resolved == base_resolved or base_resolved in resolved.parents:
            return True
    return False


def _parse_worktree_porcelain(text: str) -> list[tuple[Path, bool]]:
    entries: list[tuple[Path, bool]] = []
    current: Path | None = None
    prunable = False
    for line in text.splitlines():
        if not line.strip():
            if current is not None:
                entries.append((current, prunable))
                current = None
                prunable = False
            continue
        if line.startswith("worktree "):
            current = Path(line.removeprefix("worktree ").strip())
        elif line.startswith("prunable"):
            prunable = True
    if current is not None:
        entries.append((current, prunable))
    return entries


def check_orphan_worktrees(root: Path, *, temp_roots: Sequence[Path] | None = None) -> CheckResult:
    listing = gatelib.git(root, "worktree", "list", "--porcelain")
    if listing is None:
        return CheckResult("worktrees", "pass", "not a git repository")
    entries = _parse_worktree_porcelain(listing)
    roots = (
        tuple(temp_roots) if temp_roots is not None else (Path("/tmp"), Path(tempfile.gettempdir()))  # noqa: S108 # -- inspects temp worktrees only
    )
    orphans: list[str] = []
    for path, prunable in entries[1:]:
        if prunable:
            orphans.append(f"prunable worktree: {path}")
        elif _is_under_temp(path, roots):
            orphans.append(f"temp worktree: {path}")
    if orphans:
        return CheckResult(
            "worktrees",
            "warn",
            f"{len(orphans)} orphan/temp worktree(s)",
            tuple(orphans),
            "run `git worktree prune` or `git worktree remove <path>` for finished branches",
        )
    return CheckResult("worktrees", "pass", "no orphan temp worktrees")


@dataclass(frozen=True, slots=True)
class DoctorOptions:
    versions: Path | None = None
    home: Path | None = None
    hook_warn_ms: float = DEFAULT_HOOK_WARN_MS
    stale_lock_seconds: float = DEFAULT_STALE_LOCK_SECONDS
    repair_pins: bool = False
    prune_pins: bool = False


def run_doctor(
    root: Path,
    plugin: Path,
    *,
    options: DoctorOptions | None = None,
) -> list[CheckResult]:
    opts = options or DoctorOptions()
    results: list[CheckResult] = []
    if opts.repair_pins:
        results.append(repair_pin_cache(root, plugin, versions=opts.versions, home=opts.home))
    if opts.prune_pins:
        results.append(prune_pin_cache(root, plugin, versions=opts.versions, home=opts.home))
    results.extend(
        [
            check_pin_cache(root, plugin, versions=opts.versions, home=opts.home),
            check_hook_latency(root, plugin, warn_ms=opts.hook_warn_ms),
            check_companions(root, home=opts.home),
            check_ci_watch_and_locks(root, stale_lock_seconds=opts.stale_lock_seconds),
            check_orphan_worktrees(root),
        ]
    )
    return results


def render_text(results: Sequence[CheckResult]) -> str:
    passes = sum(item.status == "pass" for item in results)
    warns = sum(item.status == "warn" for item in results)
    fails = sum(item.status == "fail" for item in results)
    verdict = "fail" if fails else ("warn" if warns else "pass")
    lines = [f"ratchet-doctor: {verdict} ({passes} pass, {warns} warn, {fails} fail)"]
    for item in results:
        tag = f"[{item.status}]"
        lines.append(f"{tag:7s} {item.name}: {item.summary}")
        lines.extend(f"  - {detail}" for detail in item.details)
        if item.action:
            lines.append(f"  next: {item.action}")
    return "\n".join(lines) + "\n"


def render_json(results: Sequence[CheckResult]) -> str:
    passes = sum(item.status == "pass" for item in results)
    warns = sum(item.status == "warn" for item in results)
    fails = sum(item.status == "fail" for item in results)
    verdict = "fail" if fails else ("warn" if warns else "pass")
    payload = {
        "verdict": verdict,
        "counts": {"pass": passes, "warn": warns, "fail": fails},
        "checks": [item.as_dict() for item in results],
        "actions": [item.action for item in results if item.action],
    }
    return json.dumps(payload, indent=2) + "\n"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="doctor.py",
        description="Run fast deterministic Ratchet health checks.",
    )
    parser.add_argument("--root", default=".")
    parser.add_argument("--plugin", default=str(PLUGIN_ROOT))
    parser.add_argument("--versions-dir", type=Path, default=None)
    parser.add_argument("--home", type=Path, default=None)
    parser.add_argument("--hook-warn-ms", type=float, default=DEFAULT_HOOK_WARN_MS)
    parser.add_argument("--stale-lock-seconds", type=float, default=DEFAULT_STALE_LOCK_SECONDS)
    parser.add_argument("--repair-pins", action="store_true")
    parser.add_argument("--prune-pins", action="store_true")
    parser.add_argument("--json", action="store_true", dest="as_json")
    options = parser.parse_args(argv[1:])
    results = run_doctor(
        Path(options.root).resolve(),
        Path(options.plugin).resolve(),
        options=DoctorOptions(
            versions=options.versions_dir,
            home=options.home,
            hook_warn_ms=options.hook_warn_ms,
            stale_lock_seconds=options.stale_lock_seconds,
            repair_pins=options.repair_pins,
            prune_pins=options.prune_pins,
        ),
    )
    print(render_json(results) if options.as_json else render_text(results), end="")
    return 1 if any(item.status == "fail" for item in results) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
