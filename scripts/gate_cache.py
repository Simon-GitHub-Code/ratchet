#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import stat
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import IO, cast

import gatelib
import runrecord

RACY_NS = 2_000_000_000
SKIP_DIRS = frozenset(
    {
        ".git",
        "__pycache__",
        "node_modules",
        ".venv",
        ".venv-floor",
        "target",
        "dist",
        "build",
        ".next",
        ".ratchet",
        ".mypy_cache",
        ".ruff_cache",
        ".pytest_cache",
    }
)
SAFE_KEY = re.compile(r"[^A-Za-z0-9_.-]+")
DEFAULT_CACHE_DIR = Path(".ratchet/gate-cache")
MAX_CACHED_BYTES = 256 * 1024
CACHE_RECORD = "gate-cache"


@dataclass(frozen=True, slots=True)
class CacheSpec:
    root: Path
    cache_dir: Path
    key: str
    inputs: tuple[str, ...] = ()
    env_vars: tuple[str, ...] = ()
    version_cmds: tuple[str, ...] = ()
    report: Path | None = None


def bypassed() -> bool:
    return gatelib.is_ci() or (
        os.environ.get("RATCHET_NO_GATE_CACHE", "").strip().lower() not in gatelib.FALSY_ENV
    )


def parse_input_spec(spec: str) -> tuple[str, tuple[str, ...]]:
    path_part, sep, ext_part = spec.partition(":")
    if not sep:
        return path_part, ()
    exts = tuple(ext.strip() for ext in ext_part.split(",") if ext.strip())
    return path_part, exts


def _file_digest(
    full: Path,
    rel: str,
    *,
    prior_stat: dict[str, list[int | str]],
    next_stat: dict[str, list[int | str]],
    now_ns: int,
) -> str:
    st = os.lstat(full)
    if stat.S_ISLNK(st.st_mode):
        return "L:" + hashlib.sha256(os.fsencode(full.readlink())).hexdigest()
    key_stat = [st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns]
    cached = prior_stat.get(rel)
    if cached is not None and cached[:4] == key_stat and isinstance(cached[4], str):
        next_stat[rel] = cached
        return "F:" + cached[4]
    digest = hashlib.sha256(full.read_bytes()).hexdigest()
    if now_ns - st.st_mtime_ns >= RACY_NS and now_ns - st.st_ctime_ns >= RACY_NS:
        next_stat[rel] = [*key_stat, digest]
    return "F:" + digest


def _walk_spec(root: Path, rel_base: str, exts: tuple[str, ...]) -> list[tuple[str, Path]]:
    target = root / rel_base
    if not target.exists() and not target.is_symlink():
        return []
    if target.is_symlink() or target.is_file():
        return [(Path(rel_base).as_posix(), target)]
    found: list[tuple[str, Path]] = []
    for dirpath, dirnames, filenames in os.walk(target):
        dirnames[:] = sorted(name for name in dirnames if name not in SKIP_DIRS)
        base = Path(dirpath)
        for name in sorted(filenames):
            if exts and not any(name.endswith(ext) for ext in exts):
                continue
            full = base / name
            rel = full.relative_to(root).as_posix()
            found.append((rel, full))
    return found


def inputs_digest(
    root: Path,
    specs: tuple[str, ...] | list[str],
    prior_stat: dict[str, list[int | str]] | None = None,
) -> tuple[str, dict[str, list[int | str]]]:
    prior = prior_stat or {}
    next_stat: dict[str, list[int | str]] = {}
    now_ns = time.time_ns()
    hasher = hashlib.sha256()
    for spec in specs:
        rel_base, exts = parse_input_spec(spec)
        hasher.update(f"S:{spec}\0".encode())
        entries = _walk_spec(root, rel_base, exts)
        if not entries:
            hasher.update(b"M\0")
            continue
        for rel, full in entries:
            token = _file_digest(full, rel, prior_stat=prior, next_stat=next_stat, now_ns=now_ns)
            hasher.update(f"{rel}\0{token}\0".encode())
    return hasher.hexdigest(), next_stat


def _version_stamps(root: Path, commands: tuple[str, ...]) -> list[list[object]]:
    stamps: list[list[object]] = []
    for raw in commands:
        argv = shlex.split(raw)
        try:
            completed = subprocess.run(
                argv,
                cwd=root,
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError as error:
            stamps.append([raw, None, "", str(error)])
            continue
        stamps.append([raw, completed.returncode, completed.stdout, completed.stderr])
    return stamps


def _cache_path(cache_dir: Path, key: str) -> Path:
    safe = SAFE_KEY.sub("_", key).strip("._") or "gate"
    return cache_dir / f"{safe}.json"


def load_cache(path: Path) -> dict[str, object]:
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return loaded if isinstance(loaded, dict) else {}


def write_cache(path: Path, payload: dict[str, object]) -> None:
    gatelib.atomic_write(path, json.dumps(payload))


def _fingerprint(
    spec: CacheSpec,
    *,
    command: list[str],
    inputs_hash: str,
    versions: list[list[object]],
) -> str:
    body = {
        "key": spec.key,
        "command": command,
        "inputs": inputs_hash,
        "env": {name: os.environ.get(name) for name in spec.env_vars},
        "versions": versions,
    }
    return hashlib.sha256(json.dumps(body, sort_keys=True).encode("utf-8")).hexdigest()


def _tee_stream(
    pipe: IO[bytes],
    target: IO[bytes],
    captured: bytearray,
    *,
    limit: int,
) -> None:
    while chunk := pipe.read(8192):
        target.write(chunk)
        target.flush()
        remaining = limit - len(captured)
        if remaining > 0:
            captured.extend(chunk[:remaining])


def _run_streaming(
    command: list[str], cwd: Path, *, limit: int = MAX_CACHED_BYTES
) -> tuple[int, bytes, bytes]:
    out_buf = bytearray()
    err_buf = bytearray()
    with subprocess.Popen(command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        out_pipe = cast("IO[bytes]", proc.stdout)
        err_pipe = cast("IO[bytes]", proc.stderr)
        t_out = threading.Thread(
            target=_tee_stream,
            args=(out_pipe, sys.stdout.buffer, out_buf),
            kwargs={"limit": limit},
        )
        t_err = threading.Thread(
            target=_tee_stream,
            args=(err_pipe, sys.stderr.buffer, err_buf),
            kwargs={"limit": limit},
        )
        t_out.start()
        t_err.start()
        t_out.join()
        t_err.join()
        code = proc.wait()
    return code, bytes(out_buf), bytes(err_buf)


def _replay_output(cached: dict[str, object]) -> None:
    out_text = cached.get("stdout")
    err_text = cached.get("stderr")
    if isinstance(out_text, str) and out_text:
        sys.stdout.write(out_text)
        sys.stdout.flush()
    if isinstance(err_text, str) and err_text:
        sys.stderr.write(err_text)
        sys.stderr.flush()


def _record_timing(spec: CacheSpec, *, outcome: str, seconds: float, status: int) -> None:
    if spec.report is None:
        return
    runrecord.append(
        spec.report,
        {
            "kind": CACHE_RECORD,
            "key": spec.key,
            "outcome": outcome,
            "seconds": round(seconds, 3),
            "status": status,
            **runrecord.stamp(spec.root),
        },
        root=spec.root,
        who="gate_cache",
    )


def run_cached(spec: CacheSpec, command: list[str]) -> int:
    started = time.monotonic()
    if bypassed():
        code = subprocess.run(command, cwd=spec.root, check=False).returncode
        _record_timing(spec, outcome="bypass", seconds=time.monotonic() - started, status=code)
        return code
    path = _cache_path(spec.cache_dir, spec.key)
    cached = load_cache(path)
    raw_stat = cached.get("stat")
    prior_stat = raw_stat if isinstance(raw_stat, dict) else {}
    inputs_hash, next_stat = inputs_digest(spec.root, spec.inputs, prior_stat)
    versions = _version_stamps(spec.root, spec.version_cmds)
    fp = _fingerprint(spec, command=command, inputs_hash=inputs_hash, versions=versions)
    if cached.get("fingerprint") == fp:
        _replay_output(cached)
        _record_timing(spec, outcome="hit", seconds=time.monotonic() - started, status=0)
        return 0
    code, stdout_bytes, stderr_bytes = _run_streaming(command, spec.root, limit=MAX_CACHED_BYTES)
    if code == 0:
        write_cache(
            path,
            {
                "fingerprint": fp,
                "stdout": stdout_bytes.decode("utf-8", errors="replace"),
                "stderr": stderr_bytes.decode("utf-8", errors="replace"),
                "stat": next_stat,
            },
        )
    else:
        path.unlink(missing_ok=True)
    _record_timing(spec, outcome="miss", seconds=time.monotonic() - started, status=code)
    return code


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="gate_cache.py")
    parser.add_argument("--key", required=True)
    parser.add_argument("--root", type=Path, default=Path())
    parser.add_argument("--cache-dir", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--input", dest="inputs", action="append", default=[])
    parser.add_argument("--env", dest="env_vars", action="append", default=[])
    parser.add_argument("--version-cmd", dest="version_cmds", action="append", default=[])
    return parser


def main(argv: list[str]) -> int:
    split = argv.index("--") if "--" in argv else len(argv)
    parser = build_parser()
    args = parser.parse_args(argv[:split])
    command = argv[split + 1 :]
    if not command:
        parser.error("no command: give the command after '--'")
    root = args.root.resolve()
    cache_dir = (
        args.cache_dir
        if args.cache_dir is not None and args.cache_dir.is_absolute()
        else root / (args.cache_dir or DEFAULT_CACHE_DIR)
    )
    report = (
        None
        if args.report is None
        else (args.report if args.report.is_absolute() else root / args.report)
    )
    spec = CacheSpec(
        root=root,
        cache_dir=cache_dir,
        key=args.key,
        inputs=tuple(args.inputs),
        env_vars=tuple(args.env_vars),
        version_cmds=tuple(args.version_cmds),
        report=report,
    )
    return run_cached(spec, command)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
