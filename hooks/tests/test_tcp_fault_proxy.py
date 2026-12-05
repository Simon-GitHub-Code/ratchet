from __future__ import annotations

import contextlib
import json
import signal
import socket
import socketserver
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from typing import TYPE_CHECKING, cast

import pytest

import gatelib
import tcp_fault_proxy

if TYPE_CHECKING:
    from collections.abc import Iterator
    from pathlib import Path


class EchoHandler(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        conn = cast("socket.socket", self.request)
        while data := conn.recv(4096):
            conn.sendall(data)


class EchoServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


@pytest.fixture
def echo_addr() -> Iterator[tuple[str, int]]:
    with EchoServer(("127.0.0.1", 0), EchoHandler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        try:
            yield cast("tuple[str, int]", server.server_address)
        finally:
            server.shutdown()


def http_json(url: str, *, payload: bytes | None = None) -> tuple[int, dict[str, object]]:
    method = "POST" if payload is not None else "GET"
    request = urllib.request.Request(url, data=payload, method=method)  # noqa: S310 # -- loopback test control URL
    try:
        with urllib.request.urlopen(request, timeout=5.0) as response:  # noqa: S310 # -- loopback test control URL
            return response.status, json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        with error:
            return error.code, json.loads(error.read().decode("utf-8"))


def test_parse_host_port_validates_format_and_range() -> None:
    assert tcp_fault_proxy.parse_host_port("127.0.0.1:5432") == ("127.0.0.1", 5432)
    assert tcp_fault_proxy.parse_host_port("127.0.0.1:0") == ("127.0.0.1", 0)
    with pytest.raises(ValueError, match="expected HOST:PORT"):
        tcp_fault_proxy.parse_host_port("localhost")
    with pytest.raises(ValueError, match="expected HOST:PORT"):
        tcp_fault_proxy.parse_host_port(":5432")
    with pytest.raises(ValueError, match="port out of range"):
        tcp_fault_proxy.parse_host_port("127.0.0.1:-1")
    with pytest.raises(ValueError, match="port out of range"):
        tcp_fault_proxy.parse_host_port("127.0.0.1:70000")


def test_proxy_state_validation_and_updates() -> None:
    state = tcp_fault_proxy.ProxyState()
    assert state.update(["not", "a", "dict"])[0] is False
    assert state.update({"mode": "bogus"})[0] is False
    assert state.update({"mode": "pass", "delay_ms": True})[0] is False
    assert state.update({"mode": "pass", "delay_ms": -1})[0] is False
    assert state.update({"mode": "pass", "max_bytes": False})[0] is False
    assert state.update({"mode": "pass", "max_bytes": -5})[0] is False
    assert state.update({"mode": "delay", "delay_ms": 15, "max_bytes": 4}) == (True, "ok")
    snap = state.snapshot()
    assert snap["mode"] == "delay"
    assert snap["delay_ms"] == 15
    assert snap["max_bytes"] == 4


def test_pipe_stream_handles_socket_errors_and_byte_limits() -> None:
    class FakeSock:
        def __init__(self, chunks: list[bytes | OSError], *, fail_send: bool = False) -> None:
            self._chunks = list(chunks)
            self._fail_send = fail_send
            self.sent: list[bytes] = []
            self.closed = False

        def recv(self, _size: int) -> bytes:
            item = self._chunks.pop(0)
            if isinstance(item, OSError):
                raise item
            return item

        def sendall(self, data: bytes) -> None:
            if self._fail_send:
                raise OSError
            self.sent.append(data)

        def setsockopt(self, *_args: object) -> None:
            raise OSError

        def shutdown(self, _how: int) -> None:
            return None

        def close(self) -> None:
            self.closed = True

    state = tcp_fault_proxy.ProxyState()
    tcp_fault_proxy.pipe_stream(
        cast("socket.socket", FakeSock([OSError()])),
        cast("socket.socket", FakeSock([])),
        state=state,
        config=tcp_fault_proxy.FaultConfig(),
        enforce_limit=True,
    )
    tcp_fault_proxy.pipe_stream(
        cast("socket.socket", FakeSock([b"hello", b""])),
        cast("socket.socket", FakeSock([], fail_send=True)),
        state=state,
        config=tcp_fault_proxy.FaultConfig(mode="delay", delay_ms=0),
        enforce_limit=True,
    )
    dst_zero = FakeSock([])
    tcp_fault_proxy.pipe_stream(
        cast("socket.socket", FakeSock([b"abcd"])),
        cast("socket.socket", dst_zero),
        state=state,
        config=tcp_fault_proxy.FaultConfig(mode="close_after_bytes", max_bytes=0),
        enforce_limit=True,
    )
    assert dst_zero.sent == []
    assert dst_zero.closed is True

    dst_split = FakeSock([])
    tcp_fault_proxy.pipe_stream(
        cast("socket.socket", FakeSock([b"ab", b"cd", b""])),
        cast("socket.socket", dst_split),
        state=state,
        config=tcp_fault_proxy.FaultConfig(mode="close_after_bytes", max_bytes=3),
        enforce_limit=True,
    )
    assert dst_split.sent == [b"ab", b"c"]
    assert dst_split.closed is True


def test_control_endpoints_validate_requests(echo_addr: tuple[str, int]) -> None:
    state = tcp_fault_proxy.ProxyState()
    with tcp_fault_proxy.ControlServer(("127.0.0.1", 0), state) as ctrl:
        threading.Thread(target=ctrl.serve_forever, args=(0.02,), daemon=True).start()
        try:
            ctrl_addr = cast("tuple[str, int]", ctrl.server_address)
            base = f"http://{ctrl_addr[0]}:{ctrl_addr[1]}"
            assert http_json(f"{base}/missing")[0] == 404
            assert http_json(f"{base}/missing", payload=b"{}")[0] == 404
            assert http_json(f"{base}/mode", payload=b"not-json")[0] == 400
            assert http_json(f"{base}/mode", payload=b'{"mode":"nope"}')[0] == 400
            status, snap = http_json(f"{base}/status")
            assert status == 200
            assert snap["mode"] == "pass"
        finally:
            ctrl.shutdown()
    assert echo_addr[1] > 0


def send_echo(addr: tuple[str, int], data: bytes) -> bytes:
    with socket.create_connection(addr, timeout=2.0) as client:
        client.sendall(data)
        client.shutdown(socket.SHUT_WR)
        return client.recv(64)


def test_fault_proxy_modes_end_to_end(echo_addr: tuple[str, int]) -> None:
    state = tcp_fault_proxy.ProxyState()
    with (
        tcp_fault_proxy.FaultProxyServer(("127.0.0.1", 0), echo_addr, state) as proxy,
        tcp_fault_proxy.ControlServer(("127.0.0.1", 0), state) as ctrl,
    ):
        threading.Thread(target=proxy.serve_forever, args=(0.02,), daemon=True).start()
        threading.Thread(target=ctrl.serve_forever, args=(0.02,), daemon=True).start()
        try:
            proxy_addr = cast("tuple[str, int]", proxy.server_address)
            ctrl_addr = cast("tuple[str, int]", ctrl.server_address)
            base = f"http://{ctrl_addr[0]}:{ctrl_addr[1]}"

            assert send_echo(proxy_addr, b"ping") == b"ping"

            payload = json.dumps({"mode": "delay", "delay_ms": 10}).encode("utf-8")
            assert http_json(f"{base}/mode", payload=payload)[0] == 200
            started = time.monotonic()
            assert send_echo(proxy_addr, b"slow") == b"slow"
            assert time.monotonic() - started >= 0.01

            cap = json.dumps({"mode": "close_after_bytes", "max_bytes": 2}).encode("utf-8")
            assert http_json(f"{base}/mode", payload=cap)[0] == 200
            with socket.create_connection(proxy_addr, timeout=2.0) as client:
                client.sendall(b"abcdef")
                with contextlib.suppress(OSError):
                    _ = client.recv(64)

            assert http_json(f"{base}/mode", payload=b'{"mode":"reset"}')[0] == 200
            with (
                contextlib.suppress(OSError),
                socket.create_connection(proxy_addr, timeout=2.0) as client,
            ):
                client.sendall(b"x")
                _ = client.recv(64)

            assert http_json(f"{base}/mode", payload=b'{"mode":"drop"}')[0] == 200
            with socket.create_connection(proxy_addr, timeout=2.0) as client:
                assert client.recv(64) == b""

            _, final_snap = http_json(f"{base}/status")
            assert final_snap["connections"] == 5
            assert cast("int", final_snap["resets"]) >= 2
            assert final_snap["dropped"] == 1
        finally:
            proxy.shutdown()
            ctrl.shutdown()


def test_unreachable_upstream_triggers_reset() -> None:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        unused_port = sock.getsockname()[1]
    state = tcp_fault_proxy.ProxyState()
    with tcp_fault_proxy.FaultProxyServer(
        ("127.0.0.1", 0), ("127.0.0.1", unused_port), state
    ) as proxy:
        threading.Thread(target=proxy.serve_forever, args=(0.02,), daemon=True).start()
        try:
            proxy_addr = cast("tuple[str, int]", proxy.server_address)
            with (
                contextlib.suppress(OSError),
                socket.create_connection(proxy_addr, timeout=2.0) as client,
            ):
                _ = client.recv(64)
            deadline = time.monotonic() + 2.0
            while state.snapshot()["resets"] == 0 and time.monotonic() < deadline:
                time.sleep(0.01)
            assert state.snapshot()["resets"] == 1
        finally:
            proxy.shutdown()


def test_main_wraps_command_handles_errors_and_interrupts(
    echo_addr: tuple[str, int],
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    upstream = f"{echo_addr[0]}:{echo_addr[1]}"
    with pytest.raises(SystemExit):
        tcp_fault_proxy.main(["tcp_fault_proxy.py", "--upstream", upstream])
    with pytest.raises(SystemExit):
        tcp_fault_proxy.main(["tcp_fault_proxy.py", "--upstream", "bad", "--", "true"])

    probe = tmp_path / "probe.py"
    probe.write_text(
        "import os, socket, urllib.request\n"
        "host = os.environ['RATCHET_FAULT_PROXY_HOST']\n"
        "port = int(os.environ['RATCHET_FAULT_PROXY_PORT'])\n"
        "ctrl = os.environ['RATCHET_FAULT_PROXY_CONTROL']\n"
        "with urllib.request.urlopen(ctrl + '/status') as r:\n"
        "    assert r.status == 200\n"
        "with socket.create_connection((host, port), timeout=2.0) as s:\n"
        "    s.sendall(b'ok')\n"
        "    s.shutdown(socket.SHUT_WR)\n"
        "    assert s.recv(16) == b'ok'\n",
        encoding="utf-8",
    )
    rc = tcp_fault_proxy.main(
        ["tcp_fault_proxy.py", "--upstream", upstream, "--", sys.executable, str(probe)]
    )
    assert rc == 0

    fail_rc = tcp_fault_proxy.main(
        [
            "tcp_fault_proxy.py",
            "--upstream",
            upstream,
            "--",
            sys.executable,
            "-c",
            "raise SystemExit(7)",
        ]
    )
    assert fail_rc == 1

    def raise_interrupt(_cmd: list[str], _env: dict[str, str]) -> tuple[int, list[str]]:
        raise gatelib.Interrupted(signal.SIGTERM)

    monkeypatch.setattr(gatelib, "run_command", raise_interrupt)
    sig_rc = tcp_fault_proxy.main(["tcp_fault_proxy.py", "--upstream", upstream, "--", "true"])
    assert sig_rc == 128 + signal.SIGTERM


def test_cli_entrypoint_executes(echo_addr: tuple[str, int]) -> None:
    upstream = f"{echo_addr[0]}:{echo_addr[1]}"
    proc = subprocess.run(  # noqa: S603 # -- local python script invocation
        [
            sys.executable,
            str(tcp_fault_proxy.__file__),
            "--upstream",
            upstream,
            "--",
            sys.executable,
            "-c",
            "import os; assert os.environ['RATCHET_FAULT_PROXY_ADDR']",
        ],
        check=False,
    )
    assert proc.returncode == 0
