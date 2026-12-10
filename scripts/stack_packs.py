#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING

import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

PACK_SCHEMA_VERSION = 1
PACK_FILENAME = "pack.toml"
SIGNATURE_FILENAME = "pack.sig.json"
REGISTRY_FILENAME = "registry.json"
REGISTRY_PUBKEY_FILENAME = "registry.pub"
SIGNATURE_ALGORITHM = "ed25519-sha256"
DEFAULT_REGISTRY_DIR = Path(__file__).resolve().parents[1] / "packs"
ALLOWED_TOP_KEYS = frozenset({"pack", "gate", "trigger", "bite", "helpers"})
VALID_TIERS = frozenset({"0", "1", "2", "off-ci"})
HEX_32_LEN = 64
HEX_64_LEN = 128
ED_KEY_LEN = 32
ED_SIG_LEN = 64

_ED_P = (1 << 255) - 19
_ED_L = (1 << 252) + 27742317777372353535851937790883648493
_ED_D = (-121665 * pow(121666, _ED_P - 2, _ED_P)) % _ED_P
_ED_I = pow(2, (_ED_P - 1) // 4, _ED_P)
_ED_BY = (4 * pow(5, _ED_P - 2, _ED_P)) % _ED_P


def _recover_x(y: int, sign: int) -> int | None:
    if y >= _ED_P:
        return None
    y2 = (y * y) % _ED_P
    u = (y2 - 1) % _ED_P
    v = (_ED_D * y2 + 1) % _ED_P
    x = (
        u * pow(v, 3, _ED_P) * pow((u * pow(v, 7, _ED_P)) % _ED_P, (_ED_P - 5) // 8, _ED_P)
    ) % _ED_P
    vx2 = (v * x * x) % _ED_P
    if vx2 != u:
        if vx2 == (-u) % _ED_P:
            x = (x * _ED_I) % _ED_P
        else:
            return None
    if x == 0 and sign == 1:
        return None
    if (x & 1) != sign:
        x = _ED_P - x
    return x


_ED_BX = _recover_x(_ED_BY, 0)
_ED_BASE: tuple[int, int, int, int] = (
    _ED_BX or 0,
    _ED_BY,
    1,
    ((_ED_BX or 0) * _ED_BY) % _ED_P,
)


def _point_add(
    p1: tuple[int, int, int, int], p2: tuple[int, int, int, int]
) -> tuple[int, int, int, int]:
    x1, y1, z1, t1 = p1
    x2, y2, z2, t2 = p2
    a = ((y1 - x1) * (y2 - x2)) % _ED_P
    b = ((y1 + x1) * (y2 + x2)) % _ED_P
    c = (t1 * 2 * _ED_D * t2) % _ED_P
    d = (z1 * 2 * z2) % _ED_P
    e = (b - a) % _ED_P
    f = (d - c) % _ED_P
    g = (d + c) % _ED_P
    h = (b + a) % _ED_P
    return ((e * f) % _ED_P, (g * h) % _ED_P, (f * g) % _ED_P, (e * h) % _ED_P)


def _scalar_mul(point: tuple[int, int, int, int], scalar: int) -> tuple[int, int, int, int]:
    acc = (0, 1, 1, 0)
    cur = point
    exp = scalar
    while exp > 0:
        if exp & 1:
            acc = _point_add(acc, cur)
        cur = _point_add(cur, cur)
        exp >>= 1
    return acc


def _encode_point(point: tuple[int, int, int, int]) -> bytes:
    x_proj, y_proj, z_proj, _ = point
    z_inv = pow(z_proj, _ED_P - 2, _ED_P)
    x_val = (x_proj * z_inv) % _ED_P
    y_val = (y_proj * z_inv) % _ED_P
    encoded = bytearray(y_val.to_bytes(32, "little"))
    encoded[31] |= (x_val & 1) << 7
    return bytes(encoded)


def _decode_point(raw: bytes) -> tuple[int, int, int, int] | None:
    if len(raw) != ED_KEY_LEN:
        return None
    sign = (raw[31] >> 7) & 1
    y_bytes = bytearray(raw)
    y_bytes[31] &= 0x7F
    y_val = int.from_bytes(y_bytes, "little")
    x_val = _recover_x(y_val, sign)
    if x_val is None:
        return None
    return (x_val, y_val, 1, (x_val * y_val) % _ED_P)


def verify_ed25519(public_key: bytes, message: bytes, signature: bytes) -> bool:
    if len(public_key) != ED_KEY_LEN or len(signature) != ED_SIG_LEN:
        return False
    r_bytes = signature[:ED_KEY_LEN]
    s_int = int.from_bytes(signature[ED_KEY_LEN:], "little")
    if s_int >= _ED_L:
        return False
    a_point = _decode_point(public_key)
    r_point = _decode_point(r_bytes)
    if a_point is None or r_point is None:
        return False
    k_digest = hashlib.sha512(r_bytes + public_key + message).digest()
    k_int = int.from_bytes(k_digest, "little") % _ED_L
    lhs = _encode_point(_scalar_mul(_ED_BASE, s_int))
    rhs = _encode_point(_point_add(r_point, _scalar_mul(a_point, k_int)))
    return hmac.compare_digest(lhs, rhs)


class PackVerificationError(ValueError):
    pass


@dataclass(frozen=True)
class PackManifest:
    pack_id: str
    version: str
    schema_version: int
    description: str
    detect_files: tuple[str, ...]
    detect_lockfiles: tuple[str, ...]
    cache_keys: tuple[str, ...]
    junit_flags: tuple[str, ...]
    assets: tuple[str, ...]
    gates: tuple[dict[str, object], ...]
    triggers: tuple[dict[str, object], ...]
    bites: tuple[dict[str, object], ...]
    helpers: dict[str, str]


@dataclass(frozen=True)
class PackSignature:
    schema_version: int
    pack_id: str
    pack_version: str
    algorithm: str
    key_id: str
    files: dict[str, str]
    canonical_digest: str
    signature: str


@dataclass(frozen=True)
class VerifiedPack:
    manifest: PackManifest
    signature: PackSignature
    pack_dir: Path


@dataclass(frozen=True)
class RegistryEntry:
    pack_id: str
    version: str
    path: str
    description: str
    detect_files: tuple[str, ...]
    detect_lockfiles: tuple[str, ...]
    pack_sha256: str
    canonical_digest: str


@dataclass(frozen=True)
class RegistryManifest:
    schema_version: int
    key_id: str
    public_key: str
    packs: tuple[RegistryEntry, ...]


@dataclass(frozen=True)
class DetectionMatch:
    pack: VerifiedPack
    matched_files: tuple[str, ...]
    matched_lockfiles: tuple[str, ...]


def _is_safe_relative_path(rel: str) -> bool:
    if not rel or rel.startswith("/") or "\\" in rel:
        return False
    parts = PurePosixPath(rel).parts
    return all(part not in {"", ".", ".."} for part in parts)


def _decode_hex(value: str, expected_len: int, label: str) -> bytes:
    cleaned = value.strip()
    if len(cleaned) != expected_len:
        msg = f"{label} must be {expected_len} hex characters"
        raise PackVerificationError(msg)
    try:
        return bytes.fromhex(cleaned)
    except ValueError as exc:
        msg = f"{label} is not valid hex"
        raise PackVerificationError(msg) from exc


def _req_str(mapping: Mapping[str, object], key: str, ctx: str) -> str:
    raw = mapping.get(key)
    if not isinstance(raw, str) or not raw.strip():
        msg = f"{ctx}.{key} must be a non-empty string"
        raise PackVerificationError(msg)
    return raw.strip()


def _str_tuple(
    mapping: Mapping[str, object], key: str, ctx: str, *, required: bool = False
) -> tuple[str, ...]:
    raw = mapping.get(key)
    if raw is None:
        if required:
            msg = f"{ctx}.{key} must be a non-empty list of strings"
            raise PackVerificationError(msg)
        return ()
    if not isinstance(raw, list) or not all(isinstance(item, str) for item in raw):
        msg = f"{ctx}.{key} must be a list of strings"
        raise PackVerificationError(msg)
    if required and not raw:
        msg = f"{ctx}.{key} must be a non-empty list of strings"
        raise PackVerificationError(msg)
    return tuple(raw)


def _parse_pack_gates(raw_gates: object) -> tuple[dict[str, object], ...]:
    if not isinstance(raw_gates, list) or not raw_gates:
        msg = "pack must declare at least one [[gate]]"
        raise PackVerificationError(msg)
    seen: set[str] = set()
    parsed: list[dict[str, object]] = []
    for idx, item in enumerate(raw_gates):
        ctx = f"gate[{idx}]"
        if not isinstance(item, dict):
            msg = f"{ctx} must be a table"
            raise PackVerificationError(msg)
        name = _req_str(item, "name", ctx)
        if name in seen:
            msg = f"duplicate gate '{name}'"
            raise PackVerificationError(msg)
        seen.add(name)
        tier = _req_str(item, "tier", ctx)
        if tier not in VALID_TIERS:
            msg = f"{ctx}.tier '{tier}' is not valid"
            raise PackVerificationError(msg)
        _req_str(item, "question", ctx)
        _req_str(item, "command", ctx)
        _req_str(item, "tool", ctx)
        parsed.append(dict(item))
    return tuple(parsed)


def _parse_optional_tables(raw: object, label: str) -> tuple[dict[str, object], ...]:
    if raw is None:
        return ()
    if not isinstance(raw, list) or not all(isinstance(item, dict) for item in raw):
        msg = f"{label} must be an array of tables"
        raise PackVerificationError(msg)
    return tuple(dict(item) for item in raw)


def _parse_helpers(raw: object) -> dict[str, str]:
    if raw is None:
        return {"formal": "", "browser": "", "anti_tautology": ""}
    if not isinstance(raw, dict):
        msg = "[helpers] must be a table"
        raise PackVerificationError(msg)
    helpers: dict[str, str] = {}
    for key in ("formal", "browser", "anti_tautology"):
        val = raw.get(key, "")
        if not isinstance(val, str):
            msg = f"helpers.{key} must be a string"
            raise PackVerificationError(msg)
        helpers[key] = val
    return helpers


def parse_pack_toml(text: str) -> PackManifest:
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        msg = f"invalid pack TOML: {exc}"
        raise PackVerificationError(msg) from exc
    unknown = sorted(set(data) - ALLOWED_TOP_KEYS)
    if unknown:
        msg = f"unknown top-level section '{unknown[0]}'"
        raise PackVerificationError(msg)
    pack_raw = data.get("pack")
    if not isinstance(pack_raw, dict):
        msg = "missing [pack] section"
        raise PackVerificationError(msg)
    schema = pack_raw.get("schema_version")
    if schema != PACK_SCHEMA_VERSION or isinstance(schema, bool):
        msg = f"unsupported pack.schema_version {schema!r}"
        raise PackVerificationError(msg)
    assets = _str_tuple(pack_raw, "assets", "pack")
    for asset in assets:
        if not _is_safe_relative_path(asset):
            msg = f"unsafe asset path '{asset}'"
            raise PackVerificationError(msg)
    gates = _parse_pack_gates(data.get("gate"))
    triggers = _parse_optional_tables(data.get("trigger"), "trigger")
    bites = _parse_optional_tables(data.get("bite"), "bite")
    helpers = _parse_helpers(data.get("helpers"))
    return PackManifest(
        pack_id=_req_str(pack_raw, "id", "pack"),
        version=_req_str(pack_raw, "version", "pack"),
        schema_version=PACK_SCHEMA_VERSION,
        description=_req_str(pack_raw, "description", "pack"),
        detect_files=_str_tuple(pack_raw, "detect_files", "pack", required=True),
        detect_lockfiles=_str_tuple(pack_raw, "detect_lockfiles", "pack"),
        cache_keys=_str_tuple(pack_raw, "cache_keys", "pack"),
        junit_flags=_str_tuple(pack_raw, "junit_flags", "pack"),
        assets=assets,
        gates=gates,
        triggers=triggers,
        bites=bites,
        helpers=helpers,
    )


def compute_canonical_digest(pack_id: str, pack_version: str, files: Mapping[str, str]) -> bytes:
    lines = [
        "ratchet-stack-pack-v1",
        f"pack_id={pack_id}",
        f"pack_version={pack_version}",
        *(f"file:{path}={files[path]}" for path in sorted(files)),
    ]
    payload = ("\n".join(lines) + "\n").encode("utf-8")
    return hashlib.sha256(payload).digest()


def _parse_signature_json(text: str) -> PackSignature:
    try:
        data = json.loads(text)
    except json.JSONDecodeError as exc:
        msg = f"invalid signature JSON: {exc}"
        raise PackVerificationError(msg) from exc
    if not isinstance(data, dict):
        msg = "signature root must be an object"
        raise PackVerificationError(msg)
    schema = data.get("schema_version")
    if schema != PACK_SCHEMA_VERSION or isinstance(schema, bool):
        msg = f"unsupported signature.schema_version {schema!r}"
        raise PackVerificationError(msg)
    algorithm = _req_str(data, "algorithm", "signature")
    if algorithm != SIGNATURE_ALGORITHM:
        msg = f"unsupported signature algorithm '{algorithm}'"
        raise PackVerificationError(msg)
    raw_files = data.get("files")
    if not isinstance(raw_files, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in raw_files.items()
    ):
        msg = "signature.files must map strings to hex digests"
        raise PackVerificationError(msg)
    files: dict[str, str] = {}
    for rel, digest_hex in raw_files.items():
        _decode_hex(digest_hex, HEX_32_LEN, f"signature.files.{rel}")
        files[rel] = digest_hex.strip().lower()
    canonical_digest = _req_str(data, "canonical_digest", "signature").lower()
    _decode_hex(canonical_digest, HEX_32_LEN, "signature.canonical_digest")
    signature = _req_str(data, "signature", "signature").lower()
    _decode_hex(signature, HEX_64_LEN, "signature.signature")
    return PackSignature(
        schema_version=PACK_SCHEMA_VERSION,
        pack_id=_req_str(data, "pack_id", "signature"),
        pack_version=_req_str(data, "pack_version", "signature"),
        algorithm=algorithm,
        key_id=_req_str(data, "key_id", "signature"),
        files=files,
        canonical_digest=canonical_digest,
        signature=signature,
    )


def load_pubkey(pubkey_path: Path) -> bytes:
    try:
        text = pubkey_path.read_text(encoding="utf-8")
    except OSError as exc:
        msg = f"cannot read public key {pubkey_path}: {exc}"
        raise PackVerificationError(msg) from exc
    return _decode_hex(text, HEX_32_LEN, "public key")


def _verify_pack_files(pack_dir: Path, manifest: PackManifest, sig: PackSignature) -> None:
    expected_files = {PACK_FILENAME, *manifest.assets}
    if set(sig.files) != expected_files:
        msg = "signed file set does not match declared pack files"
        raise PackVerificationError(msg)
    for rel, expected_sha in sig.files.items():
        if not _is_safe_relative_path(rel):
            msg = f"unsafe signed file path '{rel}'"
            raise PackVerificationError(msg)
        target = pack_dir / rel
        try:
            content = target.read_bytes()
        except OSError as exc:
            msg = f"cannot read signed file {rel}: {exc}"
            raise PackVerificationError(msg) from exc
        actual_sha = hashlib.sha256(content).hexdigest()
        if not hmac.compare_digest(actual_sha, expected_sha):
            msg = f"SHA-256 checksum mismatch for {rel}"
            raise PackVerificationError(msg)


def verify_pack_offline(pack_dir: Path, trusted_pubkey: bytes) -> VerifiedPack:
    pack_path = pack_dir / PACK_FILENAME
    sig_path = pack_dir / SIGNATURE_FILENAME
    try:
        pack_bytes = pack_path.read_bytes()
    except OSError as exc:
        msg = f"cannot read {pack_path}: {exc}"
        raise PackVerificationError(msg) from exc
    try:
        sig_text = sig_path.read_text(encoding="utf-8")
    except OSError as exc:
        msg = f"missing signature {sig_path}: {exc}"
        raise PackVerificationError(msg) from exc
    sig = _parse_signature_json(sig_text)
    recorded_pack_sha = sig.files.get(PACK_FILENAME)
    if recorded_pack_sha is None:
        msg = "signature.files missing pack.toml digest"
        raise PackVerificationError(msg)
    actual_pack_sha = hashlib.sha256(pack_bytes).hexdigest()
    if not hmac.compare_digest(actual_pack_sha, recorded_pack_sha):
        msg = "pack.toml SHA-256 checksum mismatch"
        raise PackVerificationError(msg)
    try:
        pack_text = pack_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        msg = f"pack.toml is not valid UTF-8: {exc}"
        raise PackVerificationError(msg) from exc
    manifest = parse_pack_toml(pack_text)
    if manifest.pack_id != sig.pack_id or manifest.version != sig.pack_version:
        msg = "pack identity mismatch between manifest and signature"
        raise PackVerificationError(msg)
    _verify_pack_files(pack_dir, manifest, sig)
    recomputed = compute_canonical_digest(sig.pack_id, sig.pack_version, sig.files)
    if not hmac.compare_digest(recomputed.hex(), sig.canonical_digest):
        msg = "canonical digest mismatch"
        raise PackVerificationError(msg)
    sig_bytes = _decode_hex(sig.signature, HEX_64_LEN, "signature.signature")
    if not verify_ed25519(trusted_pubkey, recomputed, sig_bytes):
        msg = "Ed25519 signature verification failed"
        raise PackVerificationError(msg)
    return VerifiedPack(manifest=manifest, signature=sig, pack_dir=pack_dir)


def _resolve_pubkey_path(
    pack_dir: Path, pubkey_path: Path | None, registry_dir: Path | None
) -> Path:
    if pubkey_path is not None:
        return pubkey_path
    if registry_dir is not None:
        return registry_dir / REGISTRY_PUBKEY_FILENAME
    sibling = pack_dir.parent / REGISTRY_PUBKEY_FILENAME
    if sibling.is_file():
        return sibling
    return DEFAULT_REGISTRY_DIR / REGISTRY_PUBKEY_FILENAME


def verify_pack(
    pack_dir: Path,
    *,
    pubkey_path: Path | None = None,
    registry_dir: Path | None = None,
    use_binary: bool = True,
) -> VerifiedPack:
    resolved_pub = _resolve_pubkey_path(pack_dir, pubkey_path, registry_dir)
    if use_binary:
        native = ratchet_bin.resolve_binary(allow_download=False)
        if native is not None:
            proc = subprocess.run(
                [str(native), "pack", "verify", str(pack_dir), "--pubkey", str(resolved_pub)],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode != 0:
                detail = proc.stderr.strip() or proc.stdout.strip() or "native verification failed"
                raise PackVerificationError(detail)
    trusted = load_pubkey(resolved_pub)
    return verify_pack_offline(pack_dir, trusted)


def _parse_registry_entry(item: object, idx: int) -> RegistryEntry:
    ctx = f"registry.packs[{idx}]"
    if not isinstance(item, dict):
        msg = f"{ctx} must be an object"
        raise PackVerificationError(msg)
    rel_path = _req_str(item, "path", ctx)
    if not _is_safe_relative_path(rel_path):
        msg = f"unsafe registry pack path '{rel_path}'"
        raise PackVerificationError(msg)
    pack_sha256 = _req_str(item, "pack_sha256", ctx).lower()
    _decode_hex(pack_sha256, HEX_32_LEN, f"{ctx}.pack_sha256")
    canonical_digest = _req_str(item, "canonical_digest", ctx).lower()
    _decode_hex(canonical_digest, HEX_32_LEN, f"{ctx}.canonical_digest")
    return RegistryEntry(
        pack_id=_req_str(item, "id", ctx),
        version=_req_str(item, "version", ctx),
        path=rel_path,
        description=_req_str(item, "description", ctx),
        detect_files=_str_tuple(item, "detect_files", ctx),
        detect_lockfiles=_str_tuple(item, "detect_lockfiles", ctx),
        pack_sha256=pack_sha256,
        canonical_digest=canonical_digest,
    )


def parse_registry_json(text: str) -> RegistryManifest:
    try:
        data = json.loads(text)
    except json.JSONDecodeError as exc:
        msg = f"invalid registry JSON: {exc}"
        raise PackVerificationError(msg) from exc
    if not isinstance(data, dict):
        msg = "registry root must be an object"
        raise PackVerificationError(msg)
    schema = data.get("schema_version")
    if schema != PACK_SCHEMA_VERSION or isinstance(schema, bool):
        msg = f"unsupported registry.schema_version {schema!r}"
        raise PackVerificationError(msg)
    public_key = _req_str(data, "public_key", "registry").lower()
    _decode_hex(public_key, HEX_32_LEN, "registry.public_key")
    raw_packs = data.get("packs")
    if not isinstance(raw_packs, list):
        msg = "registry.packs must be an array"
        raise PackVerificationError(msg)
    entries = tuple(_parse_registry_entry(item, i) for i, item in enumerate(raw_packs))
    return RegistryManifest(
        schema_version=PACK_SCHEMA_VERSION,
        key_id=_req_str(data, "key_id", "registry"),
        public_key=public_key,
        packs=entries,
    )


def load_registry(
    registry_dir: Path | None = None,
    *,
    pubkey_path: Path | None = None,
    use_binary: bool = True,
) -> tuple[RegistryManifest, tuple[VerifiedPack, ...]]:
    reg_dir = DEFAULT_REGISTRY_DIR if registry_dir is None else registry_dir
    resolved_pub = reg_dir / REGISTRY_PUBKEY_FILENAME if pubkey_path is None else pubkey_path
    trusted = load_pubkey(resolved_pub)
    reg_path = reg_dir / REGISTRY_FILENAME
    try:
        reg_text = reg_path.read_text(encoding="utf-8")
    except OSError as exc:
        msg = f"cannot read {reg_path}: {exc}"
        raise PackVerificationError(msg) from exc
    manifest = parse_registry_json(reg_text)
    if not hmac.compare_digest(manifest.public_key, trusted.hex()):
        msg = "registry public_key does not match trusted public key"
        raise PackVerificationError(msg)
    verified: list[VerifiedPack] = []
    for entry in manifest.packs:
        pack = verify_pack(
            reg_dir / entry.path,
            pubkey_path=resolved_pub,
            registry_dir=reg_dir,
            use_binary=use_binary,
        )
        actual_sha = pack.signature.files.get(PACK_FILENAME, "")
        if (
            pack.manifest.pack_id != entry.pack_id
            or pack.manifest.version != entry.version
            or not hmac.compare_digest(actual_sha, entry.pack_sha256)
            or not hmac.compare_digest(pack.signature.canonical_digest, entry.canonical_digest)
        ):
            msg = f"registry entry '{entry.pack_id}' does not match verified pack attestation"
            raise PackVerificationError(msg)
        verified.append(pack)
    return manifest, tuple(verified)


def list_packs(
    registry_dir: Path | None = None,
    *,
    pubkey_path: Path | None = None,
    use_binary: bool = True,
) -> tuple[VerifiedPack, ...]:
    _, verified = load_registry(registry_dir, pubkey_path=pubkey_path, use_binary=use_binary)
    return verified


def detect_packs(
    repo_dir: Path,
    registry_dir: Path | None = None,
    *,
    pubkey_path: Path | None = None,
    use_binary: bool = True,
) -> tuple[DetectionMatch, ...]:
    verified = list_packs(registry_dir, pubkey_path=pubkey_path, use_binary=use_binary)
    matches: list[DetectionMatch] = []
    for pack in verified:
        matched_files = tuple(
            name for name in pack.manifest.detect_files if (repo_dir / name).exists()
        )
        matched_lockfiles = tuple(
            name for name in pack.manifest.detect_lockfiles if (repo_dir / name).exists()
        )
        if matched_files or matched_lockfiles:
            matches.append(
                DetectionMatch(
                    pack=pack,
                    matched_files=matched_files,
                    matched_lockfiles=matched_lockfiles,
                )
            )
    matches.sort(
        key=lambda m: (-(len(m.matched_files) + len(m.matched_lockfiles)), m.pack.manifest.pack_id)
    )
    return tuple(matches)


def _cmd_list(options: argparse.Namespace) -> int:
    packs = list_packs(
        options.registry,
        pubkey_path=options.pubkey,
        use_binary=not options.offline,
    )
    if options.json:
        payload = {
            "packs": [
                {
                    "id": vp.manifest.pack_id,
                    "version": vp.manifest.version,
                    "description": vp.manifest.description,
                    "canonical_digest": vp.signature.canonical_digest,
                    "verified": True,
                }
                for vp in packs
            ]
        }
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    else:
        for vp in packs:
            sys.stdout.write(
                f"{vp.manifest.pack_id} {vp.manifest.version} [verified] - "
                f"{vp.manifest.description}\n"
            )
    return 0


def _cmd_verify(options: argparse.Namespace) -> int:
    candidate = Path(options.target)
    reg_dir = DEFAULT_REGISTRY_DIR if options.registry is None else options.registry
    pack_dir = candidate if (candidate / PACK_FILENAME).is_file() else reg_dir / options.target
    vp = verify_pack(
        pack_dir,
        pubkey_path=options.pubkey,
        registry_dir=options.registry,
        use_binary=not options.offline,
    )
    if options.json:
        payload = {
            "id": vp.manifest.pack_id,
            "version": vp.manifest.version,
            "canonical_digest": vp.signature.canonical_digest,
            "verified": True,
        }
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    else:
        sys.stdout.write(
            f"verified {vp.manifest.pack_id}@{vp.manifest.version} "
            f"({vp.signature.canonical_digest})\n"
        )
    return 0


def _cmd_detect(options: argparse.Namespace) -> int:
    matches = detect_packs(
        options.repo,
        options.registry,
        pubkey_path=options.pubkey,
        use_binary=not options.offline,
    )
    if options.json:
        payload = {
            "matched": [
                {
                    "id": m.pack.manifest.pack_id,
                    "version": m.pack.manifest.version,
                    "matched_files": list(m.matched_files),
                    "matched_lockfiles": list(m.matched_lockfiles),
                    "canonical_digest": m.pack.signature.canonical_digest,
                }
                for m in matches
            ],
            "fallback": None if matches else "llm-research",
        }
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    elif not matches:
        sys.stdout.write("no matching stack pack (fallback: llm-research)\n")
    else:
        for match in matches:
            files = ",".join(match.matched_files)
            locks = ",".join(match.matched_lockfiles)
            sys.stdout.write(
                f"{match.pack.manifest.pack_id} {match.pack.manifest.version} "
                f"(files={files}, lockfiles={locks})\n"
            )
    return 0


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="stack_packs.py")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("list", "verify", "detect"):
        sub_parser = sub.add_parser(name)
        sub_parser.add_argument("--registry", type=Path)
        sub_parser.add_argument("--pubkey", type=Path)
        sub_parser.add_argument("--offline", action="store_true")
        sub_parser.add_argument("--json", action="store_true")
        if name == "verify":
            sub_parser.add_argument("target")
        elif name == "detect":
            sub_parser.add_argument("--repo", type=Path, default=Path.cwd())
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    options = _build_parser().parse_args(list(argv[1:]) if argv is not None else None)
    try:
        if options.command == "list":
            return _cmd_list(options)
        if options.command == "verify":
            return _cmd_verify(options)
        return _cmd_detect(options)
    except PackVerificationError as exc:
        sys.stderr.write(f"stack-packs: {exc}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
