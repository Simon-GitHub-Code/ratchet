#!/usr/bin/env python3
from __future__ import annotations

import argparse
import contextlib
import json
import os
import signal
import socket
import socketserver
import struct
import sys
import threading
import time
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import cast

import gatelib

VALID_MODES = frozenset({"pass", "reset", "drop", "delay", "close_after_bytes"})
CHUNK_SIZE = 4096
MAX_PORT = 65535


@dataclass(frozen=True)
class FaultConfig:
    mode: str = "pass"
    delay_ms: int = 0
    max_bytes: int = 0


def parse_host_port(spec: str) -> tuple[str, int]:
    host, sep, port_text = spec.rpartition(":")
    if not sep or not host:
        message = f"expected HOST:PORT, got {spec!r}"
        raise ValueError(message)
    port = int(port_text)
    if port < 0 or port > MAX_PORT:
        message = f"port out of range: {port}"
        raise ValueError(message)
    return host, port


def reset_socket(sock: socket.socket) -> None:
    with contextlib.suppress(OSError):
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
    with contextlib.suppress(OSError):
        sock.close()


class ProxyState:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._config = FaultConfig()
        self.connections = 0
        self.resets = 0
        self.dropped = 0
        self.forwarded_bytes = 0

    def snapshot(self) -> dict[str, object]:
        with self._lock:
            return {
                "mode": self._config.mode,
                "delay_ms": self._config.delay_ms,
                "max_bytes": self._config.max_bytes,
                "connections": self.connections,
                "resets": self.resets,
                "dropped": self.dropped,
                "forwarded_bytes": self.forwarded_bytes,
            }

    def record_connection(self) -> FaultConfig:
        with self._lock:
            self.connections += 1
            return self._config

    def record_reset(self) -> None:
        with self._lock:
            self.resets += 1

    def record_drop(self) -> None:
        with self._lock:
            self.dropped += 1

    def record_bytes(self, count: int) -> None:
        with self._lock:
            self.forwarded_bytes += count

    def update(self, payload: object) -> tuple[bool, str]:
        if not isinstance(payload, dict):
            return False, "payload must be a JSON object"
        mode = payload.get("mode", "pass")
        delay_ms = payload.get("delay_ms", 0)
        max_bytes = payload.get("max_bytes", 0)
        if not isinstance(mode, str) or mode not in VALID_MODES:
            return False, f"mode must be one of {sorted(VALID_MODES)}"
        if (
            isinstance(delay_ms, bool)
            or not isinstance(delay_ms, int)
            or delay_ms < 0
            or isinstance(max_bytes, bool)
            or not isinstance(max_bytes, int)
            or max_bytes < 0
        ):
            return False, "delay_ms and max_bytes must be non-negative integers"
        with self._lock:
            self._config = FaultConfig(mode=mode, delay_ms=delay_ms, max_bytes=max_bytes)
        return True, "ok"


def pipe_stream(
    src: socket.socket,
    dst: socket.socket,
    *,
    state: ProxyState,
    config: FaultConfig,
    enforce_limit: bool,
) -> None:
    sent = 0
    while True:
        try:
            data = src.recv(CHUNK_SIZE)
        except OSError:
            break
        if not data:
            break
        if config.mode == "delay" and config.delay_ms > 0:
            time.sleep(config.delay_ms / 1000.0)
        if enforce_limit and config.mode == "close_after_bytes":
            remaining = config.max_bytes - sent
            if remaining <= 0:
                state.record_reset()
                reset_socket(src)
                reset_socket(dst)
                return
            chunk = data[:remaining]
            with contextlib.suppress(OSError):
                dst.sendall(chunk)
            sent += len(chunk)
            state.record_bytes(len(chunk))
            if sent >= config.max_bytes:
                state.record_reset()
                reset_socket(src)
                reset_socket(dst)
                return
            continue
        try:
            dst.sendall(data)
        except OSError:
            break
        state.record_bytes(len(data))
    with contextlib.suppress(OSError):
        dst.shutdown(socket.SHUT_WR)


class TunnelHandler(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        server = cast("FaultProxyServer", self.server)
        client = cast("socket.socket", self.request)
        config = server.state.record_connection()
        if config.mode == "reset":
            server.state.record_reset()
            reset_socket(client)
            return
        if config.mode == "drop":
            server.state.record_drop()
            client.close()
            return
        try:
            upstream = socket.create_connection(server.upstream, timeout=5.0)
        except OSError:
            server.state.record_reset()
            reset_socket(client)
            return
        try:
            upstream.settimeout(None)
            down = threading.Thread(
                target=pipe_stream,
                args=(upstream, client),
                kwargs={"state": server.state, "config": config, "enforce_limit": False},
                daemon=True,
            )
            down.start()
            pipe_stream(client, upstream, state=server.state, config=config, enforce_limit=True)
            down.join(timeout=2.0)
        finally:
            upstream.close()


class FaultProxyServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(
        self,
        listen: tuple[str, int],
        upstream: tuple[str, int],
        state: ProxyState,
    ) -> None:
        super().__init__(listen, TunnelHandler)
        self.upstream = upstream
        self.state = state


class ControlHandler(BaseHTTPRequestHandler):
    def _send_json(self, code: int, body: dict[str, object]) -> None:
        raw = json.dumps(body).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self) -> None:
        server = cast("ControlServer", self.server)
        if self.path != "/status":
            self._send_json(404, {"error": "not found"})
            return
        self._send_json(200, server.state.snapshot())

    def do_POST(self) -> None:
        server = cast("ControlServer", self.server)
        if self.path != "/mode":
            self._send_json(404, {"error": "not found"})
            return
        length = int(self.headers.get("Content-Length", "0"))
        try:
            payload = json.loads(self.rfile.read(length))
        except ValueError as error:
            self._send_json(400, {"error": str(error)})
            return
        ok, message = server.state.update(payload)
        if not ok:
            self._send_json(400, {"error": message})
            return
        self._send_json(200, server.state.snapshot())

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002 # -- override
        ...


class ControlServer(ThreadingHTTPServer):
    def __init__(self, listen: tuple[str, int], state: ProxyState) -> None:
        super().__init__(listen, ControlHandler)
        self.state = state


def proxy_env(listen_addr: tuple[str, int], control_addr: tuple[str, int]) -> dict[str, str]:
    env = dict(os.environ)
    env["RATCHET_FAULT_PROXY_HOST"] = listen_addr[0]
    env["RATCHET_FAULT_PROXY_PORT"] = str(listen_addr[1])
    env["RATCHET_FAULT_PROXY_ADDR"] = f"{listen_addr[0]}:{listen_addr[1]}"
    env["RATCHET_FAULT_PROXY_CONTROL"] = f"http://{control_addr[0]}:{control_addr[1]}"
    return env


def serve(server: socketserver.BaseServer) -> None:
    signal.pthread_sigmask(signal.SIG_BLOCK, gatelib.INTERRUPTS)
    server.serve_forever(0.02)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="tcp_fault_proxy.py", usage="%(prog)s --upstream HOST:PORT [options] -- cmd..."
    )
    parser.add_argument("--upstream", required=True, help="upstream HOST:PORT")
    parser.add_argument("--listen", default="127.0.0.1:0", help="listen HOST:PORT")
    parser.add_argument("--control", default="127.0.0.1:0", help="control HTTP HOST:PORT")
    rest = argv[1:]
    split = rest.index("--") if "--" in rest else len(rest)
    options = parser.parse_args(rest[:split])
    command = rest[split + 1 :]
    if not command:
        parser.error("needs a command after --")
    try:
        upstream = parse_host_port(options.upstream)
        listen = parse_host_port(options.listen)
        control = parse_host_port(options.control)
    except ValueError as error:
        parser.error(str(error))
    state = ProxyState()
    interrupted = 0
    with (
        FaultProxyServer(listen, upstream, state) as proxy,
        ControlServer(control, state) as ctrl,
        gatelib.interrupts_raise(),
    ):
        threading.Thread(target=serve, args=(proxy,), daemon=True).start()
        threading.Thread(target=serve, args=(ctrl,), daemon=True).start()
        try:
            proxy_addr = cast("tuple[str, int]", proxy.server_address)
            ctrl_addr = cast("tuple[str, int]", ctrl.server_address)
            status, problems = gatelib.run_command(command, proxy_env(proxy_addr, ctrl_addr))
        except gatelib.Interrupted as stop:
            interrupted, status, problems = 128 + stop.signum, 1, [str(stop)]
        finally:
            proxy.shutdown()
            ctrl.shutdown()
    if problems:
        return interrupted or gatelib.report("tcp_fault_proxy", problems)
    return interrupted or status


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
