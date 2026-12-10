from __future__ import annotations

import functools
import hashlib
import http.server
import io
import json
import os
import stat
import subprocess
import sys
import tarfile
import threading
import urllib.error
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

import ratchet_bin
from ratchet_guards import hook
from tests.support import PLUGIN_ROOT, make_guard

if TYPE_CHECKING:
    from collections.abc import Sequence


def _make_manifest(root: Path, version: str = "0.28.0") -> None:
    manifest_dir = root / ".claude-plugin"
    manifest_dir.mkdir(parents=True, exist_ok=True)
    (manifest_dir / "plugin.json").write_text(
        json.dumps({"name": "ratchet", "version": version}),
        encoding="utf-8",
    )


def _make_executable(path: Path, body: bytes = b"#!/bin/sh\necho ok\n") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(body)
    path.chmod(0o755)
    return path


def _make_tar_gz(entries: Sequence[tuple[str, str, bytes]]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as archive:
        for kind, name, data in entries:
            info = tarfile.TarInfo(name=name)
            if kind == "file":
                info.type = tarfile.REGTYPE
                info.size = len(data)
                info.mode = 0o755
                archive.addfile(info, io.BytesIO(data))
            elif kind == "dir":
                info.type = tarfile.DIRTYPE
                info.mode = 0o755
                archive.addfile(info)
            elif kind == "sym":
                info.type = tarfile.SYMTYPE
                info.linkname = data.decode("utf-8")
                archive.addfile(info)
            elif kind == "lnk":
                info.type = tarfile.LNKTYPE
                info.linkname = data.decode("utf-8")
                archive.addfile(info)
            elif kind == "fifo":
                info.type = tarfile.FIFOTYPE
                archive.addfile(info)
    return buf.getvalue()


def _sha256_hex(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest()


def test_current_target_maps_supported_and_unknown_platforms() -> None:
    assert ratchet_bin.current_target("linux", "x86_64") == "linux-x86_64"
    assert ratchet_bin.current_target("linux2", "AMD64") == "linux-x86_64"
    assert ratchet_bin.current_target("linux", "aarch64") == "linux-aarch64"
    assert ratchet_bin.current_target("linux", "arm64") == "linux-aarch64"
    assert ratchet_bin.current_target("darwin", "arm64") == "macos-aarch64"
    assert ratchet_bin.current_target("darwin", "aarch64") == "macos-aarch64"
    assert ratchet_bin.current_target("darwin", "x86_64") == "macos-x86_64"
    assert ratchet_bin.current_target("darwin", "amd64") == "macos-x86_64"
    assert ratchet_bin.current_target("win32", "amd64") is None
    assert ratchet_bin.current_target("linux", "riscv64") is None
    assert ratchet_bin.current_target() in {
        "linux-x86_64",
        "linux-aarch64",
        "macos-aarch64",
        "macos-x86_64",
    }


def test_plugin_version_reads_manifest_and_rejects_invalid(tmp_path: Path) -> None:
    expected = json.loads((PLUGIN_ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))[
        "version"
    ]
    assert ratchet_bin.plugin_version() == expected

    good = tmp_path / "good"
    _make_manifest(good, "1.2.3")
    assert ratchet_bin.plugin_version(good) == "1.2.3"

    for payload in ("[]", '{"version": ""}', '{"version": 42}'):
        bad = tmp_path / f"bad-{abs(hash(payload))}"
        (bad / ".claude-plugin").mkdir(parents=True)
        (bad / ".claude-plugin/plugin.json").write_text(payload, encoding="utf-8")
        with pytest.raises(ValueError, match="invalid plugin version"):
            ratchet_bin.plugin_version(bad)


def test_expected_checksum_and_verify_sha256(tmp_path: Path) -> None:
    digest_a = "a" * 64
    digest_b = "B" * 64
    sums = (
        f"\nnot-a-checksum\n{digest_a}  other.tar.gz\n"
        f"{digest_b} *ratchet-0.28.0-linux-x86_64.tar.gz\n"
    )
    assert (
        ratchet_bin.expected_checksum(sums, "ratchet-0.28.0-linux-x86_64.tar.gz")
        == digest_b.lower()
    )
    assert ratchet_bin.expected_checksum(sums, "other.tar.gz") == digest_a
    assert ratchet_bin.expected_checksum(sums, "missing.tar.gz") is None

    sample = tmp_path / "sample.bin"
    sample.write_bytes(b"hello ratchet\n")
    assert ratchet_bin.verify_sha256(sample, _sha256_hex(b"hello ratchet\n").upper()) is True
    assert ratchet_bin.verify_sha256(sample, "0" * 64) is False


def test_resolve_binary_overrides_cache_and_offline_fallback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    plugin = tmp_path / "plugin"
    _make_manifest(plugin, "0.28.0")
    cache = tmp_path / "cache"

    explicit = _make_executable(tmp_path / "explicit" / "ratchet")
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=cache,
            env={"RATCHET_BIN": str(explicit)},
            allow_download=False,
        )
        == explicit
    )

    non_exec = tmp_path / "non_exec"
    non_exec.write_bytes(b"not executable")
    non_exec.chmod(0o644)
    for bad_path in (tmp_path / "missing", non_exec, tmp_path):
        assert (
            ratchet_bin.resolve_binary(
                plugin_root=plugin,
                cache_dir=cache,
                env={"RATCHET_BIN": str(bad_path)},
                allow_download=False,
            )
            is None
        )

    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=cache,
            env={"RATCHET_USE_LOCAL_BIN": "1"},
            allow_download=False,
        )
        is None
    )
    local_bin = _make_executable(plugin / "target" / "release" / "ratchet")
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=cache,
            env={"RATCHET_USE_LOCAL_BIN": "1"},
            allow_download=False,
        )
        == local_bin
    )

    monkeypatch.setattr(ratchet_bin, "current_target", lambda: None)
    assert (
        ratchet_bin.resolve_binary(plugin_root=plugin, cache_dir=cache, env={}, allow_download=True)
        is None
    )

    monkeypatch.setattr(ratchet_bin, "current_target", lambda: "linux-x86_64")
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=tmp_path / "no-manifest", cache_dir=cache, env={}, allow_download=True
        )
        is None
    )

    called = False

    def fail_opener(_url: str, _timeout: float) -> bytes:
        nonlocal called
        called = True
        return b""

    for env_override in (
        {"RATCHET_NO_DOWNLOAD": "1"},
        {"RATCHET_OFFLINE": "1"},
    ):
        assert (
            ratchet_bin.resolve_binary(
                plugin_root=plugin,
                cache_dir=cache,
                env=env_override,
                allow_download=True,
                opener=fail_opener,
            )
            is None
        )
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=cache,
            env={},
            allow_download=False,
            opener=fail_opener,
        )
        is None
    )
    assert called is False

    env_cache = tmp_path / "env-cache"
    cached_bin = _make_executable(env_cache / "0.28.0" / "linux-x86_64" / "ratchet")
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            env={"RATCHET_BIN_CACHE_DIR": str(env_cache)},
            allow_download=False,
        )
        == cached_bin
    )

    fake_home = tmp_path / "home"
    home_bin = _make_executable(
        fake_home / ".ratchet" / "bin" / "0.28.0" / "linux-x86_64" / "ratchet"
    )
    monkeypatch.setattr(Path, "home", classmethod(lambda _cls: fake_home))
    assert ratchet_bin.resolve_binary(plugin_root=plugin, env={}, allow_download=False) == home_bin


def test_resolve_binary_downloads_verifies_extracts_and_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    plugin = tmp_path / "plugin"
    _make_manifest(plugin, "0.28.0")
    monkeypatch.setattr(ratchet_bin, "current_target", lambda: "linux-x86_64")

    asset = "ratchet-0.28.0-linux-x86_64.tar.gz"
    script_body = b"#!/bin/sh\necho native-ok\n"
    good_tar = _make_tar_gz(
        [
            ("dir", ".", b""),
            ("file", "README.txt", b"ignored"),
            ("file", "./ratchet", script_body),
        ]
    )
    good_sums = f"{_sha256_hex(good_tar)}  {asset}\n".encode()

    def serve(payloads: dict[str, bytes]) -> ratchet_bin.Opener:
        def opener(url: str, _timeout: float) -> bytes:
            name = url.rsplit("/", 1)[-1]
            if name not in payloads:
                reason = "missing"
                raise urllib.error.URLError(reason)
            return payloads[name]

        return opener

    cache = tmp_path / "cache-ok"
    resolved = ratchet_bin.resolve_binary(
        plugin_root=plugin,
        cache_dir=cache,
        env={"RATCHET_RELEASE_BASE_URL": "https://example.test/releases/download"},
        allow_download=True,
        opener=serve({"SHA256SUMS": good_sums, asset: good_tar}),
    )
    assert resolved == cache / "0.28.0" / "linux-x86_64" / "ratchet"
    assert resolved.read_bytes() == script_body
    assert bool(resolved.stat().st_mode & stat.S_IXUSR)

    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=tmp_path / "cache-missing-entry",
            env={},
            opener=serve({"SHA256SUMS": b"0" * 64 + b"  other.tar.gz\n", asset: good_tar}),
        )
        is None
    )

    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=tmp_path / "cache-bad-hash",
            env={},
            opener=serve({"SHA256SUMS": f"{'0' * 64}  {asset}\n".encode(), asset: good_tar}),
        )
        is None
    )

    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=tmp_path / "cache-net-err",
            env={},
            opener=serve({}),
        )
        is None
    )

    corrupt = b"not a gzip archive"
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=tmp_path / "cache-corrupt",
            env={},
            opener=serve(
                {"SHA256SUMS": f"{_sha256_hex(corrupt)}  {asset}\n".encode(), asset: corrupt}
            ),
        )
        is None
    )

    bad_archives = [
        _make_tar_gz([("sym", "ratchet", b"/bin/sh")]),
        _make_tar_gz([("lnk", "ratchet", b"/bin/sh")]),
        _make_tar_gz([("file", "/ratchet", script_body)]),
        _make_tar_gz([("file", "\\ratchet", script_body)]),
        _make_tar_gz([("file", "../ratchet", script_body)]),
        _make_tar_gz([("fifo", "pipe", b"")]),
        _make_tar_gz([("file", "ratchet", script_body), ("file", "./ratchet", script_body)]),
        _make_tar_gz([("file", "other", script_body)]),
    ]
    for index, archive_bytes in enumerate(bad_archives):
        sums = f"{_sha256_hex(archive_bytes)}  {asset}\n".encode()
        assert (
            ratchet_bin.resolve_binary(
                plugin_root=plugin,
                cache_dir=tmp_path / f"cache-bad-{index}",
                env={},
                opener=serve({"SHA256SUMS": sums, asset: archive_bytes}),
            )
            is None
        )

    def fail_replace(_self: Path, _target: Path) -> Path:
        msg = "simulated replace error"
        raise OSError(msg)

    fail_cache = tmp_path / "cache-replace-fail"
    monkeypatch.setattr(Path, "replace", fail_replace)
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=fail_cache,
            env={},
            opener=serve({"SHA256SUMS": good_sums, asset: good_tar}),
        )
        is None
    )
    target_dir = fail_cache / "0.28.0" / "linux-x86_64"
    assert list(target_dir.iterdir()) == []


def test_default_opener_validates_scheme_and_fetches_from_local_http_server(
    tmp_path: Path,
) -> None:
    version = json.loads(
        (PLUGIN_ROOT / ".claude-plugin" / "plugin.json").read_text(encoding="utf-8")
    )["version"]
    plugin = tmp_path / "plugin"
    _make_manifest(plugin, version)
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=tmp_path / "cache-scheme",
            env={"RATCHET_RELEASE_BASE_URL": "file:///tmp"},
            allow_download=True,
        )
        is None
    )

    target = ratchet_bin.current_target()
    assert target is not None
    asset = f"ratchet-{version}-{target}.tar.gz"
    serve_root = tmp_path / "www"
    release_dir = serve_root / f"v{version}"
    release_dir.mkdir(parents=True)

    compiled = PLUGIN_ROOT / "target" / "release" / "ratchet"
    payload = (
        compiled.read_bytes()
        if compiled.is_file()
        else f"#!/bin/sh\necho ratchet {version}\n".encode()
    )
    tar_bytes = _make_tar_gz([("file", "ratchet", payload)])
    (release_dir / asset).write_bytes(tar_bytes)
    (release_dir / "SHA256SUMS").write_text(
        f"{_sha256_hex(tar_bytes)}  {asset}\n", encoding="utf-8"
    )

    class QuietHandler(http.server.SimpleHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            return

    handler = functools.partial(QuietHandler, directory=str(serve_root))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        port = server.server_address[1]
        cache = tmp_path / "cache-http"
        resolved = ratchet_bin.resolve_binary(
            plugin_root=plugin,
            cache_dir=cache,
            env={"RATCHET_RELEASE_BASE_URL": f"http://127.0.0.1:{port}"},
            allow_download=True,
        )
        assert resolved == cache / version / target / "ratchet"
        done = subprocess.run(  # noqa: S603 # -- verified downloaded test binary
            [str(resolved), "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0
        assert version in done.stdout
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def test_cli_resolve_exec_and_verify(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    plugin = tmp_path / "plugin"
    _make_manifest(plugin, "0.28.0")
    cache = tmp_path / "cache"
    monkeypatch.delenv("RATCHET_BIN", raising=False)
    monkeypatch.delenv("RATCHET_USE_LOCAL_BIN", raising=False)

    assert (
        ratchet_bin.main(
            [
                "ratchet_bin.py",
                "resolve",
                "--no-download",
                "--plugin-root",
                str(plugin),
                "--cache-dir",
                str(cache),
            ]
        )
        == 1
    )
    assert capsys.readouterr().err == "fallback\n"

    assert (
        ratchet_bin.main(
            [
                "ratchet_bin.py",
                "exec",
                "--no-download",
                "--plugin-root",
                str(plugin),
                "--cache-dir",
                str(cache),
                "--",
                "--version",
            ]
        )
        == 127
    )
    assert "fallback required" in capsys.readouterr().err

    binary = _make_executable(
        tmp_path / "bin" / "ratchet",
        b"#!/bin/sh\nprintf 'ran:%s\\n' \"$*\"\n",
    )
    monkeypatch.setenv("RATCHET_BIN", str(binary))

    assert ratchet_bin.main(["ratchet_bin.py", "resolve", "--no-download"]) == 0
    assert capsys.readouterr().out == f"{binary}\n"

    assert ratchet_bin.main(["ratchet_bin.py", "exec", "--no-download", "--", "version"]) == 0
    assert capsys.readouterr().out == ""

    assert ratchet_bin.main(["ratchet_bin.py", "exec", "--no-download", "version"]) == 0

    asset_file = tmp_path / "ratchet.tar.gz"
    asset_file.write_bytes(b"archive-data")
    sums_file = tmp_path / "SHA256SUMS"
    sums_file.write_text(f"{_sha256_hex(b'archive-data')}  ratchet.tar.gz\n", encoding="utf-8")

    monkeypatch.setattr(
        sys, "argv", ["ratchet_bin.py", "verify", str(asset_file), str(sums_file), "ratchet.tar.gz"]
    )
    assert ratchet_bin.main() == 0
    assert capsys.readouterr().out == "ratchet-bin: ok ratchet.tar.gz\n"

    assert (
        ratchet_bin.main(
            [
                "ratchet_bin.py",
                "verify",
                str(asset_file),
                str(tmp_path / "no-sums"),
                "ratchet.tar.gz",
            ]
        )
        == 1
    )
    assert "cannot read checksums" in capsys.readouterr().err

    assert (
        ratchet_bin.main(
            ["ratchet_bin.py", "verify", str(asset_file), str(sums_file), "missing.tar.gz"]
        )
        == 1
    )
    assert "missing checksum entry" in capsys.readouterr().err

    assert (
        ratchet_bin.main(
            [
                "ratchet_bin.py",
                "verify",
                str(tmp_path / "no-asset"),
                str(sums_file),
                "ratchet.tar.gz",
            ]
        )
        == 1
    )
    assert "cannot read asset" in capsys.readouterr().err

    asset_file.write_bytes(b"tampered")
    assert (
        ratchet_bin.main(
            ["ratchet_bin.py", "verify", str(asset_file), str(sums_file), "ratchet.tar.gz"]
        )
        == 1
    )
    assert "checksum mismatch" in capsys.readouterr().err


def test_real_compiled_binary_and_offline_hook_fallback(tmp_path: Path) -> None:
    assert (
        ratchet_bin.resolve_binary(
            plugin_root=PLUGIN_ROOT,
            cache_dir=tmp_path / "empty-cache",
            env={"RATCHET_OFFLINE": "1"},
        )
        is None
    )
    verdict = hook.decide(
        {"tool_name": "Bash", "tool_input": {"command": "git push --force"}, "cwd": str(tmp_path)},
        make_guard(),
    )
    assert verdict is not None
    assert verdict.rule == "force-push"

    local = PLUGIN_ROOT / "target" / "release" / "ratchet"
    if not local.is_file():
        return
    resolved = ratchet_bin.resolve_binary(
        plugin_root=PLUGIN_ROOT,
        cache_dir=tmp_path / "empty-cache",
        env={"RATCHET_USE_LOCAL_BIN": "1", "RATCHET_OFFLINE": "1"},
    )
    assert resolved == local
    version = subprocess.run(  # noqa: S603 # -- compiled local binary
        [str(resolved), "--version"],
        capture_output=True,
        text=True,
        check=True,
    )
    expected_version = ratchet_bin.plugin_version(PLUGIN_ROOT)
    assert f"ratchet {expected_version}" in version.stdout
    json_out = subprocess.run(  # noqa: S603 # -- compiled local binary
        [str(resolved), "version", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    parsed = json.loads(json_out.stdout)
    assert parsed["name"] == "ratchet"
    assert parsed["version"] == expected_version
    assert parsed["protocol"] == 2
    assert os.access(resolved, os.X_OK)
