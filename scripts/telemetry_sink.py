#!/usr/bin/env python3
from __future__ import annotations

import argparse
import gzip
import json
import os
import signal
import sys
import threading
import time
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, cast

import gatelib

if TYPE_CHECKING:
    from collections.abc import Iterator, Mapping

TELEMETRY_SCHEMA_VERSION = 1
EVENTS_FILENAME = "events.jsonl"
SIGNALS = ("traces", "metrics", "logs")
PATHS = {f"/v1/{name}": name for name in SIGNALS}
JSON_KEYS = {
    "traces": ("resourceSpans", "scopeSpans", "spans"),
    "metrics": ("resourceMetrics", "scopeMetrics", "metrics"),
    "logs": ("resourceLogs", "scopeLogs", "logRecords"),
}
FAST_EXPORT = {
    "OTEL_BSP_SCHEDULE_DELAY": "200",
    "OTEL_BLRP_SCHEDULE_DELAY": "200",
    "OTEL_METRIC_EXPORT_INTERVAL": "500",
}
Block = tuple[str | None, int]


def varint(data: bytes, pos: int) -> tuple[int, int]:
    value = shift = 0
    while pos < len(data):
        byte = data[pos]
        value |= (byte & 0x7F) << shift
        pos += 1
        if byte < 0x80:  # noqa: PLR2004 # -- the continuation bit
            return value, pos
        shift += 7
    message = "truncated varint"
    raise ValueError(message)


def fields(data: bytes) -> Iterator[tuple[int, bytes]]:
    pos = 0
    while pos < len(data):
        key, pos = varint(data, pos)
        number, wire = key >> 3, key & 7
        if wire == 2:  # noqa: PLR2004 # -- length-delimited
            size, pos = varint(data, pos)
            if pos + size > len(data):
                message = "truncated field"
                raise ValueError(message)
            yield number, data[pos : pos + size]
            pos += size
        elif wire == 0:
            pos = varint(data, pos)[1]
        elif wire in (1, 5):
            pos += 8 if wire == 1 else 4
        else:
            message = f"unknown wire type {wire}"
            raise ValueError(message)


def proto_service(resource: bytes) -> str | None:
    for number, pair in fields(resource):
        if number != 1:
            continue
        parts = dict(fields(pair))
        if parts.get(1) == b"service.name":
            return dict(fields(parts.get(2, b""))).get(1, b"").decode("utf-8", errors="replace")
    return None


def proto_blocks(data: bytes) -> list[Block]:
    blocks: list[Block] = []
    for number, block in fields(data):
        if number != 1:
            continue
        name, count = None, 0
        for inner, payload in fields(block):
            if inner == 1:
                name = proto_service(payload)
            elif inner == 2:  # noqa: PLR2004 # -- the repeated scope block
                count += sum(1 for field, _ in fields(payload) if field == 2)  # noqa: PLR2004
        blocks.append((name, count))
    return blocks


def items(value: object) -> list[object]:
    return value if isinstance(value, list) else []


def mapping(value: object) -> dict[str, object]:
    return value if isinstance(value, dict) else {}


def json_blocks(signal: str, data: bytes) -> list[Block]:
    top, scope, record = JSON_KEYS[signal]
    blocks: list[Block] = []
    for block in items(mapping(json.loads(data)).get(top)):
        name = None
        for attribute in items(mapping(mapping(block).get("resource")).get("attributes")):
            if mapping(attribute).get("key") == "service.name":
                value = mapping(mapping(attribute).get("value")).get("stringValue")
                name = value if isinstance(value, str) else None
        count = sum(
            len(items(mapping(part).get(record))) for part in items(mapping(block).get(scope))
        )
        blocks.append((name, count))
    return blocks


def read_body(handler: BaseHTTPRequestHandler) -> bytes:
    if "chunked" in handler.headers.get("Transfer-Encoding", "").lower():
        chunks = []
        while size := int(handler.rfile.readline().split(b";")[0], 16):
            chunks.append(handler.rfile.read(size))
            handler.rfile.readline()
        handler.rfile.readline()
        body = b"".join(chunks)
    else:
        body = handler.rfile.read(int(handler.headers.get("Content-Length", "0")))
    return (
        gzip.decompress(body)
        if "gzip" in handler.headers.get("Content-Encoding", "").lower()
        else body
    )


class Handler(BaseHTTPRequestHandler):
    def do_POST(self) -> None:
        receiver = cast("Receiver", self.server)
        signal = PATHS.get(self.path.split("?")[0])
        if signal is None:
            self.send_error(404)
            return
        kind = self.headers.get("Content-Type", "")
        is_json = "json" in kind.lower()
        try:
            body = read_body(self)
            blocks = json_blocks(signal, body) if is_json else proto_blocks(body)
        except (ValueError, OSError, EOFError, zlib.error) as error:
            with receiver.lock:
                receiver.rejected.append(f"{signal}: an export could not be read: {error}")
            self.send_error(400)
            return
        with receiver.lock:
            receiver.blocks[signal].extend(blocks)
        reply = b"{}" if is_json else b""
        self.send_response(200)
        self.send_header("Content-Type", kind or "application/x-protobuf")
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002 # -- the override
        ...


class Receiver(ThreadingHTTPServer):
    def __init__(self, port: int) -> None:
        super().__init__(("127.0.0.1", port), Handler)
        self.lock = threading.Lock()
        self.blocks: dict[str, list[Block]] = {name: [] for name in SIGNALS}
        self.rejected: list[str] = []

    def judge(self, required: list[str], service: str) -> list[str]:
        with self.lock:
            seen = {name: list(self.blocks[name]) for name in required}
            rejected = list(self.rejected)
        problems: list[str] = []
        for name, blocks in seen.items():
            if not blocks:
                problems.append(f"{name}: nothing arrived at the sink")
            elif not any(count for _, count in blocks):
                problems.append(f"{name}: only empty exports arrived")
            elif not any(who == service and count for who, count in blocks):
                named = sorted({who or "(no service.name)" for who, _ in blocks})
                problems.append(f"{name}: arrived for service.name {named}, expected {service!r}")
        return [*problems, *rejected]


def exporter_env(port: int) -> dict[str, str]:
    own = {f"OTEL_EXPORTER_OTLP_{name.upper()}_ENDPOINT" for name in SIGNALS}
    env = {key: value for key, value in os.environ.items() if key not in own}
    env["OTEL_EXPORTER_OTLP_ENDPOINT"] = f"http://127.0.0.1:{port}"
    env.setdefault("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")
    for key, value in FAST_EXPORT.items():
        env.setdefault(key, value)
    return env


def default_telemetry_dir() -> Path:
    override = os.environ.get("RATCHET_TELEMETRY_DIR", "").strip()
    if override:
        return Path(override)
    return Path.home() / ".ratchet" / "telemetry"


def record_event(event: Mapping[str, object], *, telemetry_dir: Path | None = None) -> Path:
    kind = event.get("kind")
    repo = event.get("repo")
    if not isinstance(kind, str) or not kind.strip():
        msg = "telemetry event requires a non-empty 'kind'"
        raise ValueError(msg)
    if not isinstance(repo, str) or not repo.strip():
        msg = "telemetry event requires a non-empty 'repo'"
        raise ValueError(msg)
    version = event.get("version", TELEMETRY_SCHEMA_VERSION)
    if version != TELEMETRY_SCHEMA_VERSION or isinstance(version, bool):
        msg = f"unsupported telemetry schema version {version!r}"
        raise ValueError(msg)
    ts = event.get("ts")
    normalized_ts = int(time.time()) if ts is None else ts
    if not isinstance(normalized_ts, int) or isinstance(normalized_ts, bool) or normalized_ts < 0:
        msg = "telemetry event 'ts' must be a non-negative integer"
        raise ValueError(msg)
    payload: dict[str, object] = {
        **event,
        "version": TELEMETRY_SCHEMA_VERSION,
        "ts": normalized_ts,
        "kind": kind.strip(),
        "repo": repo.strip(),
    }
    target_dir = default_telemetry_dir() if telemetry_dir is None else telemetry_dir
    target_dir.mkdir(parents=True, exist_ok=True)
    dest = target_dir / EVENTS_FILENAME
    with dest.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(payload, separators=(",", ":")) + "\n")
    return dest


def serve(receiver: Receiver) -> None:
    signal.pthread_sigmask(signal.SIG_BLOCK, gatelib.INTERRUPTS)
    receiver.serve_forever(0.02)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="telemetry_sink.py", usage="%(prog)s [options] -- cmd...")
    parser.add_argument("--service", required=True, help="the service.name every signal must carry")
    parser.add_argument("--require", default=",".join(SIGNALS), help="comma-separated signals")
    parser.add_argument(
        "--wait", type=float, default=10.0, help="seconds to wait after the command"
    )
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--telemetry-dir", default=None)
    rest = argv[1:]
    split = rest.index("--") if "--" in rest else len(rest)
    options = parser.parse_args(rest[:split])
    command = rest[split + 1 :]
    required = [name.strip() for name in options.require.split(",") if name.strip()]
    unknown = [name for name in required if name not in SIGNALS]
    if unknown or not required or not command:
        parser.error("needs signals from traces,metrics,logs and a command after --")
    interrupted = 0
    started = time.monotonic()
    with Receiver(options.port) as receiver, gatelib.interrupts_raise():
        threading.Thread(target=serve, args=(receiver,), daemon=True).start()
        try:
            _, problems = gatelib.run_command(command, exporter_env(receiver.server_address[1]))
            deadline = time.monotonic() + options.wait
            while receiver.judge(required, options.service) and time.monotonic() < deadline:
                time.sleep(0.05)
        except gatelib.Interrupted as stop:
            interrupted, problems = 128 + stop.signum, [str(stop)]
        finally:
            receiver.shutdown()
    problems += receiver.judge(required, options.service)
    if not problems:
        print(f"telemetry_sink: {', '.join(required)} arrived for service.name {options.service!r}")
    if options.telemetry_dir or os.environ.get("RATCHET_TELEMETRY_ENABLED") == "1":
        dest_dir = Path(options.telemetry_dir) if options.telemetry_dir else default_telemetry_dir()
        record_event(
            {
                "kind": "gate_run",
                "repo": Path.cwd().name or "repo",
                "branch": "",
                "gate": "telemetry-sink",
                "tier": "1",
                "status": "pass" if not problems else "fail",
                "duration_s": round(time.monotonic() - started, 4),
                "cache_hit": None,
                "caught_defect": bool(problems),
            },
            telemetry_dir=dest_dir,
        )
    status = gatelib.report("telemetry_sink", problems)
    return interrupted or status


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
