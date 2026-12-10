#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence

    Opener = Callable[[str, float], bytes]

BINARY_NAME = "ratchet"
DEFAULT_RELEASE_BASE_URL = "https://github.com/Simon-GitHub-Code/ratchet/releases/download"
DOWNLOAD_TIMEOUT_SECONDS = 30.0
PLUGIN_ROOT = Path(__file__).resolve().parents[1]
SHA256_LINE = re.compile(r"^([0-9a-fA-F]{64})\s+\*?(.+)$")
TARGET_MAP: dict[tuple[str, str], str] = {
    ("linux", "x86_64"): "linux-x86_64",
    ("linux", "amd64"): "linux-x86_64",
    ("linux", "aarch64"): "linux-aarch64",
    ("linux", "arm64"): "linux-aarch64",
    ("darwin", "arm64"): "macos-aarch64",
    ("darwin", "aarch64"): "macos-aarch64",
    ("darwin", "x86_64"): "macos-x86_64",
    ("darwin", "amd64"): "macos-x86_64",
}


def current_target(sys_platform: str | None = None, machine: str | None = None) -> str | None:
    plat = (sys.platform if sys_platform is None else sys_platform).lower()
    if plat.startswith("linux"):
        os_name = "linux"
    elif plat == "darwin":
        os_name = "darwin"
    else:
        return None
    arch = (platform.machine() if machine is None else machine).lower()
    return TARGET_MAP.get((os_name, arch))


def plugin_version(plugin_root: Path | None = None) -> str:
    root = PLUGIN_ROOT if plugin_root is None else plugin_root
    manifest = root / ".claude-plugin" / "plugin.json"
    data = json.loads(manifest.read_text(encoding="utf-8"))
    version = data.get("version") if isinstance(data, dict) else None
    if not isinstance(version, str) or not version.strip():
        msg = f"invalid plugin version in {manifest}"
        raise ValueError(msg)
    return version.strip()


def expected_checksum(sums_text: str, asset_name: str) -> str | None:
    for raw_line in sums_text.splitlines():
        match = SHA256_LINE.match(raw_line.strip())
        if match is not None and match.group(2).strip() == asset_name:
            return match.group(1).lower()
    return None


def verify_sha256(path: Path, expected_hex: str) -> bool:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest().lower() == expected_hex.strip().lower()


def _is_executable_file(path: Path) -> bool:
    try:
        info = path.stat()
    except OSError:
        return False
    return stat.S_ISREG(info.st_mode) and bool(info.st_mode & stat.S_IXUSR)


def _default_opener(url: str, timeout: float) -> bytes:
    if not url.startswith(("https://", "http://")):
        msg = f"unsupported URL scheme: {url}"
        raise ValueError(msg)
    with urllib.request.urlopen(url, timeout=timeout) as response:  # noqa: S310 # -- scheme checked above
        data: bytes = response.read()
    return data


def _safe_member_parts(name: str) -> tuple[str, ...] | None:
    if name.startswith(("/", "\\")):
        return None
    raw_parts = PurePosixPath(name).parts
    if ".." in raw_parts:
        return None
    return tuple(part for part in raw_parts if part != ".")


def _extract_verified_binary(archive_path: Path) -> bytes | None:
    binary_bytes: bytes | None = None
    with tarfile.open(archive_path, "r:gz") as archive:
        for member in archive.getmembers():
            parts = _safe_member_parts(member.name)
            if parts is None or member.issym() or member.islnk():
                return None
            if member.isdir():
                continue
            if not member.isfile():
                return None
            if parts == (BINARY_NAME,):
                if binary_bytes is not None:
                    return None
                extracted = archive.extractfile(member)
                if extracted is None:  # pragma: no cover # -- isfile() guarantees a stream
                    return None
                binary_bytes = extracted.read()
    return binary_bytes


def _atomic_install(destination: Path, payload: bytes) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{BINARY_NAME}.", dir=destination.parent)
    staging = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(payload)
        staging.chmod(0o755)
        staging.replace(destination)
    except BaseException:
        staging.unlink(missing_ok=True)
        raise


def _download_and_install(
    *,
    version: str,
    target: str,
    destination: Path,
    base_url: str,
    opener: Opener,
) -> Path | None:
    asset_name = f"{BINARY_NAME}-{version}-{target}.tar.gz"
    prefix = f"{base_url.rstrip('/')}/v{version}"
    temp_dir = Path(tempfile.mkdtemp(prefix="ratchet-bin-"))
    try:
        sums_text = opener(f"{prefix}/SHA256SUMS", DOWNLOAD_TIMEOUT_SECONDS).decode("utf-8")
        expected = expected_checksum(sums_text, asset_name)
        if expected is None:
            return None
        archive_path = temp_dir / asset_name
        archive_path.write_bytes(opener(f"{prefix}/{asset_name}", DOWNLOAD_TIMEOUT_SECONDS))
        if not verify_sha256(archive_path, expected):
            return None
        payload = _extract_verified_binary(archive_path)
        if payload is None:
            return None
        _atomic_install(destination, payload)
    except (OSError, tarfile.TarError, urllib.error.URLError, ValueError):
        return None
    finally:
        shutil.rmtree(temp_dir, ignore_errors=True)
    return destination


def _cache_root(cache_dir: Path | None, env: Mapping[str, str]) -> Path:
    if cache_dir is not None:
        return cache_dir
    override = env.get("RATCHET_BIN_CACHE_DIR", "").strip()
    if override:
        return Path(override)
    return Path.home() / ".ratchet" / "bin"


def _local_override(root: Path, env: Mapping[str, str]) -> tuple[bool, Path | None]:
    explicit = env.get("RATCHET_BIN", "").strip()
    if explicit:
        candidate = Path(explicit)
        return True, candidate if _is_executable_file(candidate) else None
    if env.get("RATCHET_USE_LOCAL_BIN") == "1":
        local = root / "target" / "release" / BINARY_NAME
        if _is_executable_file(local):
            return True, local
    return False, None


def resolve_binary(
    *,
    plugin_root: Path | None = None,
    cache_dir: Path | None = None,
    env: Mapping[str, str] | None = None,
    allow_download: bool = True,
    opener: Opener | None = None,
) -> Path | None:
    active_env = os.environ if env is None else env
    root = PLUGIN_ROOT if plugin_root is None else plugin_root
    handled, overridden = _local_override(root, active_env)
    if handled:
        return overridden
    target = current_target()
    if target is None:
        return None
    try:
        version = plugin_version(root)
    except (OSError, ValueError):
        return None
    cached = _cache_root(cache_dir, active_env) / version / target / BINARY_NAME
    if _is_executable_file(cached):
        return cached
    offline = (
        not allow_download
        or active_env.get("RATCHET_NO_DOWNLOAD") == "1"
        or active_env.get("RATCHET_OFFLINE") == "1"
    )
    if offline:
        return None
    base_url = active_env.get("RATCHET_RELEASE_BASE_URL", "").strip() or DEFAULT_RELEASE_BASE_URL
    return _download_and_install(
        version=version,
        target=target,
        destination=cached,
        base_url=base_url,
        opener=_default_opener if opener is None else opener,
    )


def _cmd_resolve(options: argparse.Namespace) -> int:
    resolved = resolve_binary(
        plugin_root=options.plugin_root,
        cache_dir=options.cache_dir,
        allow_download=not options.no_download,
    )
    if resolved is None:
        sys.stderr.write("fallback\n")
        return 1
    sys.stdout.write(f"{resolved}\n")
    return 0


def _cmd_exec(options: argparse.Namespace) -> int:
    resolved = resolve_binary(
        plugin_root=options.plugin_root,
        cache_dir=options.cache_dir,
        allow_download=not options.no_download,
    )
    if resolved is None:
        sys.stderr.write("ratchet-bin: native binary unavailable; fallback required\n")
        return 127
    extra = list(options.args)
    if extra and extra[0] == "--":
        extra = extra[1:]
    return subprocess.run([str(resolved), *extra], check=False).returncode


def _cmd_verify(options: argparse.Namespace) -> int:
    try:
        sums_text = Path(options.sha256sums).read_text(encoding="utf-8")
    except OSError as error:
        sys.stderr.write(f"ratchet-bin: cannot read checksums: {error}\n")
        return 1
    expected = expected_checksum(sums_text, options.asset)
    if expected is None:
        sys.stderr.write(f"ratchet-bin: missing checksum entry for {options.asset}\n")
        return 1
    target_file = Path(options.file)
    try:
        ok = verify_sha256(target_file, expected)
    except OSError as error:
        sys.stderr.write(f"ratchet-bin: cannot read asset: {error}\n")
        return 1
    if not ok:
        sys.stderr.write(f"ratchet-bin: checksum mismatch for {options.asset}\n")
        return 1
    sys.stdout.write(f"ratchet-bin: ok {options.asset}\n")
    return 0


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="ratchet_bin.py")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("resolve", "exec"):
        sub_parser = sub.add_parser(name)
        sub_parser.add_argument("--no-download", action="store_true")
        sub_parser.add_argument("--plugin-root", type=Path)
        sub_parser.add_argument("--cache-dir", type=Path)
        if name == "exec":
            sub_parser.add_argument("args", nargs=argparse.REMAINDER)
    verify_parser = sub.add_parser("verify")
    verify_parser.add_argument("file", type=Path)
    verify_parser.add_argument("sha256sums", type=Path)
    verify_parser.add_argument("asset")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    options = _build_parser().parse_args(list(argv[1:]) if argv is not None else None)
    if options.command == "resolve":
        return _cmd_resolve(options)
    if options.command == "exec":
        return _cmd_exec(options)
    return _cmd_verify(options)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
