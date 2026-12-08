from __future__ import annotations

import contextlib
import contextvars
import errno
import hashlib
import json
import math
import os
import stat
import subprocess
import tempfile
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, BinaryIO

import gatelib
import markdown_text
import plugin_pin

if TYPE_CHECKING:
    from collections.abc import Generator, Iterator

RUN = "RATCHET_RUN"
NO_RUN = "none: RATCHET_RUN is not set"
NO_TREE = "unknown: the tree's content could not be read"
TIER = "tier"
PRODUCER = "report-producer"
CACHE_MISSING = "cache-missing"
CACHE_RESTORE = "cache-restore"
COLD_BUILD = "cold-build"
FAULT = "fault"
MACHINE_FIELDS = ("cores", "load", "k", "share", "m", "machine_read")
GATE_FIELDS = ("lane", "start", "cpu", "alone")
TIMING = gatelib.STATE / "timing.jsonl"
SPEED = "## Speed"
CACHE = "Cache"
LOCAL_CACHES = "Local caches"
LINE = 2**20
TAIL_WINDOW = 2**20
MAX_BYTES = 2 * 2**20
KEEP_BYTES = 2**20
INDEX_MODES = frozenset({"100644", "100755", "120000"})
FOLDER = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
READ = os.O_RDONLY | os.O_NONBLOCK | os.O_NOCTTY | os.O_CLOEXEC
APPEND = os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY | os.O_CLOEXEC
TOO_LONG = "the record is too long to keep; shorten the name it carries"
SPECIAL = "it is not a regular file; remove it"
FULL = "no space left for it; free some space"
NOT_WRITABLE = "permission denied; make it and its folder writable"
NOT_A_FOLDER = "its folder is not a folder; remove what is there"
REFUSED = {
    errno.ELOOP: "it or its folder is a symbolic link; remove the link",
    errno.EISDIR: "it is a directory; remove it",
    errno.EEXIST: NOT_A_FOLDER,
    errno.ENOTDIR: NOT_A_FOLDER,
    errno.EACCES: NOT_WRITABLE,
    errno.EPERM: NOT_WRITABLE,
    errno.ENOSPC: FULL,
    errno.EDQUOT: FULL,
    errno.EFBIG: FULL,
}
UNRECORDED: set[tuple[Path, str]] = set()


def _file_entry(root: Path, name: str) -> tuple[bytes, bytes] | None:
    path = root / name
    try:
        mode = path.lstat().st_mode
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(mode):
        return b"120000", plugin_pin.object_id(b"blob", os.fsencode(path.readlink()))
    if stat.S_ISREG(mode):
        kind = b"100755" if mode & stat.S_IXUSR else b"100644"
        return kind, plugin_pin.object_id(b"blob", path.read_bytes())
    return None


def _git_stdout(root: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, check=True
    ).stdout.decode()


def content_id(root: Path) -> str:
    staged = _git_stdout(root, "ls-files", "-s", "-z")
    dirty = _git_stdout(root, "-c", "core.fileMode=true", "diff-files", "--name-only", "-z")
    others = _git_stdout(root, "ls-files", "-z", "--others", "--exclude-standard")
    disk_paths = {
        name
        for name in (dirty + others).split("\0")
        if name and Path(name).parts[0] != gatelib.STATE.name
    }
    entries: dict[str, tuple[bytes, bytes]] = {}
    for record in staged.split("\0"):
        if not record:
            continue
        meta, name = record.split("\t", 1)
        if name in disk_paths or Path(name).parts[0] == gatelib.STATE.name:
            continue
        mode, oid, _ = meta.split(" ", 2)
        if mode in INDEX_MODES:
            entries[name] = (mode.encode(), bytes.fromhex(oid))
    for name in disk_paths:
        entry = _file_entry(root, name)
        if entry is not None:
            entries[name] = entry
    digest = hashlib.sha1(usedforsecurity=False)
    for name in sorted(entries):
        kind, oid_bytes = entries[name]
        digest.update(kind + b" " + os.fsencode(name) + b"\0" + oid_bytes)
    return digest.hexdigest()


def tree_id(root: Path) -> str:
    try:
        return content_id(root)
    except (subprocess.CalledProcessError, OSError):
        return NO_TREE


def stamp(root: Path, tree: str | None = None) -> dict[str, str]:
    return {
        "at": datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "run": os.environ.get(RUN) or NO_RUN,
        "tree": tree if tree is not None else tree_id(root),
    }


def kept(line: bytes) -> bool:
    return len(line) < LINE


def opened(folder: int, name: str) -> tuple[int, bool]:
    try:
        return os.open(name, os.O_RDWR | APPEND, 0o666, dir_fd=folder), True
    except PermissionError:
        return os.open(name, os.O_WRONLY | APPEND, 0o666, dir_fd=folder), False


def written(path: Path, line: bytes) -> str | None:
    if not kept(line):
        return TOO_LONG
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        folder = os.open(path.parent, FOLDER)
        try:
            handle, readable = opened(folder, path.name)
        finally:
            os.close(folder)
        try:
            held = os.fstat(handle)
            if not stat.S_ISREG(held.st_mode):
                return SPECIAL
            if held.st_size and not (readable and os.pread(handle, 1, held.st_size - 1) == b"\n"):
                line = b"\n" + line
            if os.write(handle, line) < len(line):
                return FULL
        finally:
            os.close(handle)
    except OSError as error:
        cure = "remove or replace it, or make it writable"
        return REFUSED.get(error.errno or 0, f"{error.strerror or error}; {cure}")
    return None


def append(path: Path, record: dict[str, object], *, root: Path, who: str = "ratchet") -> bool:
    why = written(path, (json.dumps(record) + "\n").encode())
    if why is not None and (path, why) not in UNRECORDED:
        UNRECORDED.add((path, why))
        print(f"{who}: not recorded: {os.path.relpath(path, root)}: {why}", flush=True)
    return why is None


def _skip_line(handle: BinaryIO) -> None:
    while (rest := handle.readline(LINE)) and not rest.endswith(b"\n"):
        pass


def lines(path: Path, *, window: int | None = None) -> Iterator[bytes]:
    try:
        with os.fdopen(os.open(path, READ), "rb") as handle:
            info = os.fstat(handle.fileno())
            if not stat.S_ISREG(info.st_mode):
                return
            if window is not None and info.st_size > window:
                handle.seek(info.st_size - window)
                _skip_line(handle)
            while line := handle.readline(LINE):
                if kept(line):
                    yield line
                elif not line.endswith(b"\n"):
                    _skip_line(handle)
    except OSError:
        return


def trim(path: Path, *, max_bytes: int = MAX_BYTES, keep_bytes: int = KEEP_BYTES) -> bool:
    temp: Path | None = None
    try:
        with os.fdopen(os.open(path, READ | os.O_NOFOLLOW), "rb") as handle:
            info = os.fstat(handle.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_size <= max_bytes:
                return False
            start = max(0, info.st_size - keep_bytes)
            handle.seek(start)
            tail = handle.read()
        kept_tail = tail.partition(b"\n")[2] if start else tail
        fd, name = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
        temp = Path(name)
        with os.fdopen(fd, "wb") as out:
            out.write(kept_tail)
        temp.replace(path)
    except OSError:
        if temp is not None:
            temp.unlink(missing_ok=True)
        return False
    return True


def finite(value: object) -> bool:
    return isinstance(value, int | float) and not isinstance(value, bool) and 0 <= value < math.inf


def well_formed(record: dict[str, object]) -> bool:
    if record.get("kind") != FAULT:
        return True
    return (
        isinstance(record.get("gate"), str)
        and isinstance(record.get("bite"), str)
        and finite(record.get("seconds"))
        and isinstance(record.get("narrowed"), bool)
    )


def read(path: Path, *, window: int | None = None) -> Iterator[dict[str, object]]:
    for line in lines(path, window=window):
        try:
            record = json.loads(line.decode("utf-8", errors="replace"))
        except (ValueError, RecursionError):
            continue
        if isinstance(record, dict) and well_formed(record):
            yield record


@dataclass
class Facts:
    seconds: dict[str, float] = field(default_factory=dict)
    missing: list[object] | None = None
    faults: dict[tuple[object, object], tuple[float, bool]] = field(default_factory=dict)
    restored: dict[tuple[str, ...], int] = field(default_factory=dict)
    restored_runs: dict[tuple[str, ...], str] = field(default_factory=dict)
    producer_counts: dict[tuple[str, str], int] = field(default_factory=dict)
    latest_producer_run: dict[str, str] = field(default_factory=dict)


HELD: contextvars.ContextVar[dict[Path, Facts] | None] = contextvars.ContextVar(
    "held", default=None
)


@contextlib.contextmanager
def read_once() -> Generator[None, None, None]:
    token = HELD.set({})
    try:
        yield
    finally:
        HELD.reset(token)


def record_restore(record: dict[str, object], found: Facts) -> None:
    size, raw_paths = record.get("bytes"), record.get("paths", [])
    if (
        isinstance(size, int)
        and not isinstance(size, bool)
        and size >= 0
        and isinstance(raw_paths, list)
        and all(isinstance(item, str) for item in raw_paths)
        and not (size == 0 and record.get("miss") is True)
    ):
        key = tuple(raw_paths)
        run_id = record.get("run")
        if isinstance(run_id, str) and run_id and run_id != NO_RUN:
            if found.restored_runs.get(key) == run_id:
                found.restored[key] = max(found.restored[key], size)
            else:
                found.restored_runs[key] = run_id
                found.restored[key] = size
        else:
            found.restored_runs.pop(key, None)
            found.restored[key] = size


def record_producer(record: dict[str, object], found: Facts) -> None:
    run_id = record.get("run")
    if not isinstance(run_id, str) or not run_id or run_id == NO_RUN:
        return
    kind = record.get("kind")
    if kind == PRODUCER:
        name = record.get("producer")
    elif "kind" not in record:
        name = record.get("key")
    else:
        return
    if isinstance(name, str) and name:
        pair = (run_id, name)
        found.producer_counts[pair] = found.producer_counts.get(pair, 0) + 1
        found.latest_producer_run[name] = run_id


def facts(path: Path) -> Facts:
    held = HELD.get()
    if held is not None and path in held:
        return held[path]
    found = Facts()
    for record in read(path):
        kind, key, seconds = record.get("kind"), record.get("key"), record.get("seconds")
        record_producer(record, found)
        if isinstance(seconds, int | float):
            if isinstance(key, str):
                found.seconds[key] = float(seconds)
            if kind == FAULT:
                place = (record.get("gate"), record.get("bite"))
                found.faults[place] = (float(seconds), record.get("narrowed") is True)
        if kind == TIER:
            found.missing = []
        elif kind == CACHE_MISSING and found.missing is not None:
            found.missing.append(record.get("path"))
        elif kind == CACHE_RESTORE:
            record_restore(record, found)
    if held is not None:
        held[path] = found
    return found


def cache_paths(binding: str) -> list[str]:
    line = markdown_text.bullets(markdown_text.section(binding, SPEED)).get(LOCAL_CACHES, "")
    if line.startswith("<"):
        return []
    return [span for span in markdown_text.ticked(line) if " " not in span]


def ci_cache_paths(binding: str) -> list[str]:
    line = markdown_text.bullets(markdown_text.section(binding, SPEED)).get(CACHE, "")
    if line.startswith("<") or line.lower().startswith("none:"):
        return []
    return [span for span in markdown_text.ticked(line) if " " not in span]


def exists(root: Path, path: str) -> bool:
    place = root / Path(path).expanduser()
    anchor = Path(place.anchor)
    return any(anchor.glob(str(place.relative_to(anchor))))


def missing_cache(root: Path) -> list[str]:
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    return [path for path in cache_paths(binding) if not exists(root, path)]
