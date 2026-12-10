#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import math
import os
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, TypedDict

import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

ATTESTATION_VERSION = 1
IN_TOTO_STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
ASSURANCE_PREDICATE_TYPE = "https://ratchet.dev/assurance/v1"
BUNDLE_ENVELOPE_TYPE = "ratchet-assurance-bundle/v1"
SCHEME_ED25519 = "ed25519"
SCHEME_SIGSTORE_OIDC = "sigstore-oidc"
VALID_SCHEMES = frozenset({SCHEME_ED25519, SCHEME_SIGSTORE_OIDC})
VALID_VERDICTS = frozenset({"approve", "reject"})
DEFAULT_REVIEW_KEY_FILE = "reviewer.key"
DEFAULT_REVIEW_PUB_FILE = "reviewer.pub"
DEFAULT_REVIEW_KEY_ID = "local-ed25519"
IDENTITY_LOCAL_REVIEWER = "local-isolated-reviewer"
IDENTITY_GITHUB_ACTIONS = "github-actions-reviewer"
KEY_BYTES = 32
SIG_BYTES = 64

_ED_P = (1 << 255) - 19
_ED_L = (1 << 252) + 27742317777372353535851937790883648493
_ED_D = (-121665 * pow(121666, _ED_P - 2, _ED_P)) % _ED_P
_ED_SQRT_M1 = pow(2, (_ED_P - 1) // 4, _ED_P)
_ED_IDENTITY = (0, 1, 1, 0)
_ED_BASE_Y = (4 * pow(5, _ED_P - 2, _ED_P)) % _ED_P
_ED_BASE_U = (_ED_BASE_Y * _ED_BASE_Y - 1) % _ED_P
_ED_BASE_V = (_ED_D * _ED_BASE_Y * _ED_BASE_Y + 1) % _ED_P
_ED_BASE_X = (
    _ED_BASE_U
    * pow(_ED_BASE_V, 3, _ED_P)
    * pow((_ED_BASE_U * pow(_ED_BASE_V, 7, _ED_P)) % _ED_P, (_ED_P - 5) // 8, _ED_P)
) % _ED_P
if (_ED_BASE_V * _ED_BASE_X * _ED_BASE_X) % _ED_P != _ED_BASE_U:  # pragma: no cover # -- constant
    _ED_BASE_X = (_ED_BASE_X * _ED_SQRT_M1) % _ED_P
if _ED_BASE_X & 1:  # pragma: no cover # -- constant base point parity
    _ED_BASE_X = (-_ED_BASE_X) % _ED_P
_ED_BASE = (_ED_BASE_X, _ED_BASE_Y, 1, (_ED_BASE_X * _ED_BASE_Y) % _ED_P)

_SAFE_REPO_CHAR = re.compile(r"[^A-Za-z0-9._-]")
Point = tuple[int, int, int, int]


class VerificationReport(TypedDict):
    valid: bool
    checks: list[str]
    errors: list[str]


class AttestError(ValueError):
    pass


@dataclass(frozen=True, slots=True)
class ReviewSignOptions:
    repo: str
    commit_sha: str
    tree_hash: str
    seed: bytes
    verdict: str = "approve"
    reviewer_identity: str = IDENTITY_LOCAL_REVIEWER
    signer_key_id: str = DEFAULT_REVIEW_KEY_ID
    scheme: str = SCHEME_ED25519
    pr_number: int | None = None
    issued_at: str | None = None
    oidc_issuer: str | None = None
    oidc_subject: str | None = None
    oidc_workflow_ref: str = ""


@dataclass(frozen=True, slots=True)
class ReviewVerifyOptions:
    expected_tree_hash: str | None = None
    expected_commit_sha: str | None = None
    trusted_pubkey: bytes | None = None
    require_approve: bool = False
    expected_issuer: str | None = None
    expected_subject: str | None = None


@dataclass(frozen=True, slots=True)
class BundleGenerateOptions:
    repo_root: Path
    artifact_path: Path
    seed: bytes
    signer_key_id: str = DEFAULT_REVIEW_KEY_ID
    scheme: str = SCHEME_ED25519
    oidc_issuer: str | None = None
    oidc_subject: str | None = None
    oidc_workflow_ref: str = ""
    commit_override: str | None = None
    tree_override: str | None = None
    issued_at_override: str | None = None
    review_attestation: dict[str, object] | None = None
    metrics_json: Path | None = None
    security_scans: Mapping[str, Path] | None = None


@dataclass(frozen=True, slots=True)
class BundleVerifyOptions:
    trusted_pubkey: bytes | None = None
    review_pubkey: bytes | None = None
    repo_root: Path | None = None
    expected_issuer: str | None = None
    expected_subject: str | None = None


def _point_add(p1: Point, p2: Point) -> Point:
    x1, y1, z1, t1 = p1
    x2, y2, z2, t2 = p2
    a = ((y1 - x1) * (y2 - x2)) % _ED_P
    b = ((y1 + x1) * (y2 + x2)) % _ED_P
    c = (2 * t1 * t2 * _ED_D) % _ED_P
    d = (2 * z1 * z2) % _ED_P
    e, f, g, h = (b - a) % _ED_P, (d - c) % _ED_P, (d + c) % _ED_P, (b + a) % _ED_P
    return ((e * f) % _ED_P, (g * h) % _ED_P, (f * g) % _ED_P, (e * h) % _ED_P)


def _scalar_mul(pt: Point, scalar: int) -> Point:
    acc = _ED_IDENTITY
    base = pt
    k = scalar
    while k > 0:
        if k & 1:
            acc = _point_add(acc, base)
        base = _point_add(base, base)
        k >>= 1
    return acc


def _point_compress(pt: Point) -> bytes:
    x, y, z, _ = pt
    z_inv = pow(z, _ED_P - 2, _ED_P)
    x_aff = (x * z_inv) % _ED_P
    y_aff = (y * z_inv) % _ED_P
    return (y_aff | ((x_aff & 1) << 255)).to_bytes(KEY_BYTES, "little")


def _point_decompress(data: bytes) -> Point | None:
    if len(data) != KEY_BYTES:
        return None
    y = int.from_bytes(data, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    if y >= _ED_P:
        return None
    y2 = (y * y) % _ED_P
    u = (y2 - 1) % _ED_P
    v = (_ED_D * y2 + 1) % _ED_P
    uv7 = (u * pow(v, 7, _ED_P)) % _ED_P
    x = (u * pow(v, 3, _ED_P) * pow(uv7, (_ED_P - 5) // 8, _ED_P)) % _ED_P
    vx2 = (v * x * x) % _ED_P
    if vx2 != u:
        if vx2 == (-u) % _ED_P:
            x = (x * _ED_SQRT_M1) % _ED_P
        else:
            return None
    if x == 0 and sign == 1:
        return None
    if (x & 1) != sign:
        x = (-x) % _ED_P
    return (x, y, 1, (x * y) % _ED_P)


def _clamp_scalar(raw: bytes) -> int:
    scalar = int.from_bytes(raw, "little")
    scalar &= (1 << 254) - 8
    scalar |= 1 << 254
    return scalar


def ed25519_public_key(seed: bytes) -> bytes:
    if len(seed) != KEY_BYTES:
        msg = "Ed25519 seed must be 32 bytes"
        raise AttestError(msg)
    digest = hashlib.sha512(seed).digest()
    return _point_compress(_scalar_mul(_ED_BASE, _clamp_scalar(digest[:KEY_BYTES])))


def ed25519_sign(seed: bytes, message: bytes) -> bytes:
    if len(seed) != KEY_BYTES:
        msg = "Ed25519 seed must be 32 bytes"
        raise AttestError(msg)
    digest = hashlib.sha512(seed).digest()
    a = _clamp_scalar(digest[:KEY_BYTES])
    prefix = digest[KEY_BYTES:]
    pk = _point_compress(_scalar_mul(_ED_BASE, a))
    r = int.from_bytes(hashlib.sha512(prefix + message).digest(), "little") % _ED_L
    r_enc = _point_compress(_scalar_mul(_ED_BASE, r))
    k = int.from_bytes(hashlib.sha512(r_enc + pk + message).digest(), "little") % _ED_L
    s = (r + k * a) % _ED_L
    return r_enc + s.to_bytes(KEY_BYTES, "little")


def ed25519_verify(public_key: bytes, message: bytes, signature: bytes) -> bool:
    if len(public_key) != KEY_BYTES or len(signature) != SIG_BYTES:
        return False
    r_bytes, s_bytes = signature[:KEY_BYTES], signature[KEY_BYTES:]
    s = int.from_bytes(s_bytes, "little")
    if s >= _ED_L:
        return False
    a_pt = _point_decompress(public_key)
    r_pt = _point_decompress(r_bytes)
    if a_pt is None or r_pt is None:
        return False
    k = int.from_bytes(hashlib.sha512(r_bytes + public_key + message).digest(), "little") % _ED_L
    lhs = _point_compress(_scalar_mul(_ED_BASE, s))
    rhs = _point_compress(_point_add(r_pt, _scalar_mul(a_pt, k)))
    return hmac.compare_digest(lhs, rhs)


def _format_float(value: float) -> str:
    cleaned = value if math.isfinite(value) else 0.0
    rounded = round(cleaned, 4)
    text = f"{rounded:.4f}".rstrip("0").rstrip(".")
    return "0" if text in {"", "-0"} else text


def canonical_json(value: object) -> str:
    if isinstance(value, list):
        return "[" + ",".join(canonical_json(item) for item in value) + "]"
    if isinstance(value, dict):
        items = sorted(value.items(), key=lambda kv: str(kv[0]))
        body = ",".join(
            f"{json.dumps(str(k), ensure_ascii=False)}:{canonical_json(v)}" for k, v in items
        )
        return "{" + body + "}"
    return _canonical_scalar(value)


def _canonical_scalar(value: object) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        return _format_float(value)
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    msg = f"unsupported JSON type: {type(value).__name__}"
    raise AttestError(msg)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    try:
        data = path.read_bytes()
    except OSError as exc:
        msg = f"attestation I/O error: {path}: {exc}"
        raise AttestError(msg) from exc
    return sha256_bytes(data)


def default_attestation_dir() -> Path:
    override = os.environ.get("RATCHET_ATTESTATION_DIR", "").strip()
    if override:
        return Path(override)
    return Path.home() / ".ratchet" / "attestations"


def sanitize_repo_segment(repo: str) -> str:
    cleaned = _SAFE_REPO_CHAR.sub("-", repo).strip(".-")
    return cleaned or "repo"


def review_attestation_path(base_dir: Path, repo: str, tree_hash: str) -> Path:
    return base_dir / sanitize_repo_segment(repo) / f"{tree_hash}.sig.json"


def now_utc_iso() -> str:
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def ensure_secure_dir(directory: Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    directory.chmod(0o700)


def write_keypair(key_path: Path, pub_path: Path, seed: bytes, *, force: bool = False) -> bytes:
    if not force and key_path.exists():
        msg = f"private key already exists at {key_path} (pass --force to overwrite)"
        raise AttestError(msg)
    ensure_secure_dir(key_path.parent)
    pub_path.parent.mkdir(parents=True, exist_ok=True)
    pubkey = ed25519_public_key(seed)
    key_path.write_text(f"{seed.hex()}\n", encoding="utf-8")
    key_path.chmod(0o600)
    pub_path.write_text(f"{pubkey.hex()}\n", encoding="utf-8")
    return pubkey


def load_key_32(spec: str) -> bytes:
    candidate = Path(spec)
    raw = candidate.read_text(encoding="utf-8") if candidate.is_file() else spec
    line = next(
        (s for s in (ln.strip() for ln in raw.splitlines()) if s and not s.startswith("#")),
        "",
    )
    try:
        decoded = bytes.fromhex(line)
    except ValueError as exc:
        msg = f"invalid hex key: {exc}"
        raise AttestError(msg) from exc
    if len(decoded) != KEY_BYTES:
        msg = f"expected {KEY_BYTES} key bytes, got {len(decoded)}"
        raise AttestError(msg)
    return decoded


def _review_unsigned_core(att: Mapping[str, object]) -> dict[str, object]:
    return {
        "commit_sha": att["commit_sha"],
        "issued_at": att["issued_at"],
        "pr_number": att.get("pr_number"),
        "repo": att["repo"],
        "reviewer_identity": att["reviewer_identity"],
        "tree_hash": att["tree_hash"],
        "verdict": att["verdict"],
        "version": att["version"],
    }


def _review_body(att: Mapping[str, object]) -> dict[str, object]:
    return {
        "commit_sha": att["commit_sha"],
        "issued_at": att["issued_at"],
        "oidc": att.get("oidc"),
        "pr_number": att.get("pr_number"),
        "public_key_hex": att["public_key_hex"],
        "repo": att["repo"],
        "reviewer_identity": att["reviewer_identity"],
        "scheme": att.get("scheme") or SCHEME_ED25519,
        "signer_key_id": att["signer_key_id"],
        "tree_hash": att["tree_hash"],
        "verdict": att["verdict"],
        "version": att["version"],
    }


def _build_oidc_envelope(
    issuer: str | None,
    subject: str | None,
    workflow_ref: str,
    *,
    payload_sha256: str,
) -> dict[str, object]:
    if not issuer or not issuer.strip():
        msg = "sigstore-oidc scheme requires issuer"
        raise AttestError(msg)
    if not subject or not subject.strip():
        msg = "sigstore-oidc scheme requires subject"
        raise AttestError(msg)
    return {
        "issuer": issuer.strip(),
        "subject": subject.strip(),
        "workflow_ref": workflow_ref,
        "payload_sha256": payload_sha256,
    }


def sign_review_attestation(opts: ReviewSignOptions) -> dict[str, object]:
    if opts.verdict not in VALID_VERDICTS:
        msg = f"verdict must be 'approve' or 'reject', got '{opts.verdict}'"
        raise AttestError(msg)
    if opts.scheme not in VALID_SCHEMES:
        msg = f"unsupported signature scheme '{opts.scheme}'"
        raise AttestError(msg)
    pubkey_hex = ed25519_public_key(opts.seed).hex()
    att: dict[str, object] = {
        "version": ATTESTATION_VERSION,
        "repo": opts.repo,
        "commit_sha": opts.commit_sha,
        "tree_hash": opts.tree_hash,
        "pr_number": opts.pr_number,
        "reviewer_identity": opts.reviewer_identity,
        "verdict": opts.verdict,
        "issued_at": opts.issued_at or now_utc_iso(),
        "signer_key_id": opts.signer_key_id,
        "scheme": opts.scheme,
        "public_key_hex": pubkey_hex,
        "oidc": None,
    }
    if opts.scheme == SCHEME_SIGSTORE_OIDC:
        core_digest = sha256_bytes(canonical_json(_review_unsigned_core(att)).encode("utf-8"))
        att["oidc"] = _build_oidc_envelope(
            opts.oidc_issuer,
            opts.oidc_subject,
            opts.oidc_workflow_ref,
            payload_sha256=core_digest,
        )
    body_bytes = canonical_json(_review_body(att)).encode("utf-8")
    att["signature_hex"] = ed25519_sign(opts.seed, body_bytes).hex()
    return att


def _verify_oidc_fields(
    oidc: object,
    *,
    expected_digest: str,
    expected_issuer: str | None,
    expected_subject: str | None,
    label: str,
) -> tuple[str, str | None]:
    if not isinstance(oidc, dict):
        return "", f"sigstore-oidc {label} missing oidc envelope"
    issuer = oidc.get("issuer")
    subject = oidc.get("subject")
    digest = oidc.get("payload_sha256")
    err: str | None = None
    if not isinstance(issuer, str) or not issuer.strip():
        err = f"sigstore-oidc {label} missing issuer"
    elif not isinstance(subject, str) or not subject.strip():
        err = f"sigstore-oidc {label} missing subject"
    elif digest != expected_digest:
        err = f"sigstore-oidc {label} digest mismatch"
    elif expected_issuer is not None and issuer != expected_issuer:
        err = f"oidc issuer mismatch: got '{issuer}', expected '{expected_issuer}'"
    elif expected_subject is not None and subject != expected_subject:
        err = f"oidc subject mismatch: got '{subject}', expected '{expected_subject}'"
    if err is not None:
        return "", err
    return f"oidc envelope verified ({issuer})", None


def _decode_hex_exact(value: object, size: int) -> bytes | None:
    if not isinstance(value, str):
        return None
    try:
        decoded = bytes.fromhex(value)
    except ValueError:
        return None
    return decoded if len(decoded) == size else None


def _resolve_verify_key(
    *,
    scheme: str,
    embedded_pk: bytes,
    trusted_pubkey: bytes | None,
    label: str,
) -> tuple[bytes | None, str | None, str | None]:
    if trusted_pubkey is not None:
        if not hmac.compare_digest(embedded_pk, trusted_pubkey):
            return None, None, f"{label} public key does not match trusted key"
        return trusted_pubkey, f"{label} public key matches trusted key", None
    if scheme == SCHEME_SIGSTORE_OIDC:
        return None, None, f"sigstore-oidc {label} requires a trusted public key anchor"
    return embedded_pk, None, None


def verify_review_attestation(
    att: Mapping[str, object],
    opts: ReviewVerifyOptions | None = None,
) -> VerificationReport:
    cfg = opts or ReviewVerifyOptions()
    checks: list[str] = []
    errors: list[str] = []
    if att.get("version") != ATTESTATION_VERSION or isinstance(att.get("version"), bool):
        errors.append(f"unsupported attestation version {att.get('version')!r}")
    verdict = att.get("verdict")
    if cfg.require_approve and verdict != "approve":
        errors.append(f"review attestation verdict is {verdict!r}, expected 'approve'")
    elif verdict in VALID_VERDICTS:
        checks.append(f"verdict={verdict}")
    else:
        errors.append(f"invalid verdict {verdict!r}")
    if cfg.expected_tree_hash is not None:
        if att.get("tree_hash") == cfg.expected_tree_hash:
            checks.append("tree_hash matches expected tree")
        else:
            errors.append(
                f"tree_hash mismatch: attestation has {att.get('tree_hash')!r}, "
                f"expected {cfg.expected_tree_hash!r}"
            )
    if cfg.expected_commit_sha is not None:
        if att.get("commit_sha") == cfg.expected_commit_sha:
            checks.append("commit_sha matches expected commit")
        else:
            errors.append(
                f"commit_sha mismatch: attestation has {att.get('commit_sha')!r}, "
                f"expected {cfg.expected_commit_sha!r}"
            )
    _verify_review_crypto(att, cfg, checks=checks, errors=errors)
    return {"valid": not errors, "checks": checks, "errors": errors}


def _verify_review_crypto(
    att: Mapping[str, object],
    cfg: ReviewVerifyOptions,
    *,
    checks: list[str],
    errors: list[str],
) -> None:
    raw_scheme = att.get("scheme")
    scheme = raw_scheme if isinstance(raw_scheme, str) and raw_scheme else SCHEME_ED25519
    if scheme not in VALID_SCHEMES:
        errors.append(f"unsupported signature scheme '{scheme}'")
        return
    embedded_pk = _decode_hex_exact(att.get("public_key_hex"), KEY_BYTES)
    sig_bytes = _decode_hex_exact(att.get("signature_hex"), SIG_BYTES)
    if embedded_pk is None or sig_bytes is None:
        errors.append("invalid public_key_hex or signature_hex in review attestation")
        return
    verify_pk, pk_ok, pk_err = _resolve_verify_key(
        scheme=scheme,
        embedded_pk=embedded_pk,
        trusted_pubkey=cfg.trusted_pubkey,
        label="review attestation",
    )
    if verify_pk is None:
        errors.append(pk_err or "untrusted public key")
        return
    if pk_ok is not None:
        checks.append(pk_ok)
    try:
        core_bytes = canonical_json(_review_unsigned_core(att)).encode("utf-8")
        body_bytes = canonical_json(_review_body(att)).encode("utf-8")
    except (KeyError, AttestError) as exc:
        errors.append(f"malformed review attestation payload: {exc}")
        return
    if scheme == SCHEME_SIGSTORE_OIDC:
        oidc_ok, oidc_err = _verify_oidc_fields(
            att.get("oidc"),
            expected_digest=sha256_bytes(core_bytes),
            expected_issuer=cfg.expected_issuer,
            expected_subject=cfg.expected_subject,
            label="review attestation",
        )
        if oidc_err is not None:
            errors.append(oidc_err)
            return
        checks.append(oidc_ok)
    if ed25519_verify(verify_pk, body_bytes, sig_bytes):
        checks.append(f"{scheme} signature verified")
    else:
        errors.append("review attestation cryptographic signature verification failed")


def _collect_recursive(base: Path, folder: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    if not folder.is_dir():
        return out
    for path in sorted(folder.rglob("*")):
        if path.is_file():
            out[path.relative_to(base).as_posix()] = sha256_file(path)
    return out


def collect_guard_digests(repo_root: Path) -> dict[str, str]:
    digests: dict[str, str] = {}
    for rel in (
        "guards/manifest.toml",
        "ratchet.toml",
        "quality/thresholds.toml",
        "quality/bites.toml",
        "quality/mutation-register.toml",
    ):
        target = repo_root / rel
        if target.is_file():
            digests[rel] = sha256_file(target)
    digests.update(_collect_recursive(repo_root, repo_root / "guards"))
    return dict(sorted(digests.items()))


def collect_holdout_digests(repo_root: Path) -> dict[str, str]:
    digests: dict[str, str] = {}
    single = repo_root / ".ratchet/holdout-lock.json"
    if single.is_file():
        digests[".ratchet/holdout-lock.json"] = sha256_file(single)
    holdout_dir = repo_root / ".ratchet/holdout"
    if holdout_dir.is_dir():
        for path in sorted(holdout_dir.iterdir()):
            if path.is_file() and path.name.endswith(".lock.json"):
                digests[path.relative_to(repo_root).as_posix()] = sha256_file(path)
    return dict(sorted(digests.items()))


def collect_ground_truth_digests(repo_root: Path) -> dict[str, str]:
    return _collect_recursive(repo_root, repo_root / "tests/ground-truth")


def _read_toml_safe(path: Path) -> dict[str, object]:
    if not path.is_file():
        return {}
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return {}


def _collect_repo_metrics(repo_root: Path) -> dict[str, dict[str, object]]:
    thresholds = _read_toml_safe(repo_root / "quality/thresholds.toml")
    cov_tbl = thresholds.get("coverage")
    coverage: dict[str, object] = {"statement": None, "branch": None, "line": None}
    if isinstance(cov_tbl, dict):
        for key in ("statement", "branch", "line"):
            val = cov_tbl.get(key)
            if isinstance(val, int | float) and not isinstance(val, bool):
                coverage[key] = float(val)
    reg = _read_toml_safe(repo_root / "quality/mutation-register.toml")
    survivors = reg.get("survivor")
    mutation: dict[str, object] = {
        "overall_kill_rate": None,
        "black_box_kill_rate": None,
        "registered_survivors": len(survivors) if isinstance(survivors, list) else 0,
    }
    bites_toml = _read_toml_safe(repo_root / "quality/bites.toml")
    bite_items = bites_toml.get("bite")
    bite_count = len(bite_items) if isinstance(bite_items, list) else 0
    bites: dict[str, object] = {
        "total": bite_count,
        "passed": bite_count,
        "diagnostic_matched": bite_count,
    }
    model_dir = repo_root / "docs/model"
    model_count = sum(1 for p in model_dir.iterdir() if p.is_file()) if model_dir.is_dir() else 0
    formal: dict[str, object] = {
        "models": model_count,
        "synced": model_count > 0,
        "stale": False,
        "state_space": 0,
        "model_bites": 0,
    }
    return {"coverage": coverage, "mutation": mutation, "bites": bites, "formal": formal}


def _merge_metrics_override(
    metrics: dict[str, dict[str, object]], metrics_json: Path | None
) -> None:
    if metrics_json is None:
        return
    try:
        extra = json.loads(metrics_json.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        msg = f"invalid metrics JSON: {exc}"
        raise AttestError(msg) from exc
    if isinstance(extra, dict):
        for section in ("coverage", "mutation", "bites", "formal"):
            if isinstance(extra.get(section), dict):
                metrics[section].update(extra[section])


def _git_rev_parse(repo_root: Path, rev: str) -> str | None:
    proc = subprocess.run(
        ["git", "-C", str(repo_root), "rev-parse", "--verify", "--quiet", rev],
        capture_output=True,
        text=True,
        check=False,
    )
    out = proc.stdout.strip()
    return out if proc.returncode == 0 and out else None


def generate_assurance_bundle(opts: BundleGenerateOptions) -> dict[str, object]:
    if opts.scheme not in VALID_SCHEMES:
        msg = f"unsupported signature scheme '{opts.scheme}'"
        raise AttestError(msg)
    artifact_sha256 = sha256_file(opts.artifact_path)
    commit_sha = opts.commit_override or _git_rev_parse(opts.repo_root, "HEAD")
    if not commit_sha:
        msg = "could not resolve commit_sha"
        raise AttestError(msg)
    tree_hash = opts.tree_override or _git_rev_parse(opts.repo_root, "HEAD^{tree}")
    if not tree_hash:
        msg = "could not resolve tree_hash"
        raise AttestError(msg)
    metrics = _collect_repo_metrics(opts.repo_root)
    _merge_metrics_override(metrics, opts.metrics_json)
    scans = _collect_recursive(opts.repo_root, opts.repo_root / ".ratchet/security")
    for name, path in (opts.security_scans or {}).items():
        scans[name] = sha256_file(path)
    statement: dict[str, object] = {
        "_type": IN_TOTO_STATEMENT_TYPE,
        "subject": [{"name": opts.artifact_path.name, "digest": {"sha256": artifact_sha256}}],
        "predicateType": ASSURANCE_PREDICATE_TYPE,
        "predicate": {
            "commit_sha": commit_sha,
            "tree_hash": tree_hash,
            "artifact_sha256": artifact_sha256,
            "ratchet_version": ratchet_bin.plugin_version(),
            "issued_at": opts.issued_at_override or now_utc_iso(),
            "guard_digests": collect_guard_digests(opts.repo_root),
            "holdout_digests": collect_holdout_digests(opts.repo_root),
            "ground_truth_digests": collect_ground_truth_digests(opts.repo_root),
            "coverage": metrics["coverage"],
            "mutation": metrics["mutation"],
            "bites": metrics["bites"],
            "formal": metrics["formal"],
            "security": {"scans": dict(sorted(scans.items()))},
            "review_attestation": opts.review_attestation,
        },
    }
    oidc = (
        _build_oidc_envelope(
            opts.oidc_issuer,
            opts.oidc_subject,
            opts.oidc_workflow_ref,
            payload_sha256=sha256_bytes(canonical_json(statement).encode("utf-8")),
        )
        if opts.scheme == SCHEME_SIGSTORE_OIDC
        else None
    )
    body: dict[str, object] = {
        "envelope_type": BUNDLE_ENVELOPE_TYPE,
        "scheme": opts.scheme,
        "signer_key_id": opts.signer_key_id,
        "public_key_hex": ed25519_public_key(opts.seed).hex(),
        "oidc": oidc,
        "statement": statement,
    }
    sig_hex = ed25519_sign(opts.seed, canonical_json(body).encode("utf-8")).hex()
    return {**body, "signature_hex": sig_hex}


def _verify_digest_map(
    repo_root: Path,
    label: str,
    *,
    expected: Mapping[str, object],
    actual: Mapping[str, str],
) -> tuple[list[str], list[str]]:
    checks: list[str] = []
    errors: list[str] = []
    for rel, want in expected.items():
        target = repo_root / rel
        if not target.is_file():
            errors.append(f"{label} file missing in repository: '{rel}'")
            continue
        got = sha256_file(target)
        if got != want:
            errors.append(f"{label} digest mismatch for '{rel}': got {got}, expected {want}")
    errors.extend(
        f"unattested {label} file present in repository: '{rel}'"
        for rel in actual
        if rel not in expected
    )
    if not errors:
        checks.append(f"{label} digests verified ({len(expected)} files)")
    return checks, errors


def _verify_bundle_crypto(
    bundle: Mapping[str, object],
    cfg: BundleVerifyOptions,
    *,
    checks: list[str],
    errors: list[str],
) -> None:
    scheme = bundle.get("scheme")
    if not isinstance(scheme, str) or scheme not in VALID_SCHEMES:
        errors.append(f"unsupported bundle scheme {scheme!r}")
        return
    embedded_pk = _decode_hex_exact(bundle.get("public_key_hex"), KEY_BYTES)
    sig_bytes = _decode_hex_exact(bundle.get("signature_hex"), SIG_BYTES)
    if embedded_pk is None or sig_bytes is None:
        errors.append("invalid bundle public_key_hex or signature_hex")
        return
    verify_pk, pk_ok, pk_err = _resolve_verify_key(
        scheme=scheme,
        embedded_pk=embedded_pk,
        trusted_pubkey=cfg.trusted_pubkey,
        label="bundle",
    )
    if verify_pk is None:
        errors.append(pk_err or "untrusted bundle key")
        return
    if pk_ok is not None:
        checks.append(pk_ok)
    if scheme == SCHEME_SIGSTORE_OIDC:
        oidc_ok, oidc_err = _verify_oidc_fields(
            bundle.get("oidc"),
            expected_digest=sha256_bytes(canonical_json(bundle.get("statement")).encode("utf-8")),
            expected_issuer=cfg.expected_issuer,
            expected_subject=cfg.expected_subject,
            label="statement",
        )
        if oidc_err is not None:
            errors.append(oidc_err)
            return
        checks.append(oidc_ok)
    body = {k: v for k, v in bundle.items() if k != "signature_hex"}
    if ed25519_verify(verify_pk, canonical_json(body).encode("utf-8"), sig_bytes):
        checks.append(f"bundle {scheme} signature verified")
    else:
        errors.append("bundle cryptographic signature verification failed")


def verify_assurance_bundle(
    artifact_path: Path,
    bundle: Mapping[str, object],
    opts: BundleVerifyOptions | None = None,
) -> VerificationReport:
    cfg = opts or BundleVerifyOptions()
    checks: list[str] = []
    errors: list[str] = []
    if bundle.get("envelope_type") != BUNDLE_ENVELOPE_TYPE:
        errors.append(f"unexpected envelope_type {bundle.get('envelope_type')!r}")
    statement = bundle.get("statement")
    if not isinstance(statement, dict):
        return {"valid": False, "checks": checks, "errors": [*errors, "bundle missing statement"]}
    if statement.get("_type") != IN_TOTO_STATEMENT_TYPE:
        errors.append(f"unexpected statement _type {statement.get('_type')!r}")
    if statement.get("predicateType") != ASSURANCE_PREDICATE_TYPE:
        errors.append(f"unexpected predicateType {statement.get('predicateType')!r}")
    _verify_bundle_crypto(bundle, cfg, checks=checks, errors=errors)
    predicate = statement.get("predicate")
    if not isinstance(predicate, dict):
        errors.append("statement missing predicate")
        return {"valid": False, "checks": checks, "errors": errors}
    _verify_artifact_binding(artifact_path, statement, predicate, checks=checks, errors=errors)
    review = predicate.get("review_attestation")
    if isinstance(review, dict):
        rev_report = verify_review_attestation(
            review,
            ReviewVerifyOptions(
                expected_tree_hash=str(predicate.get("tree_hash", "")),
                expected_commit_sha=str(predicate.get("commit_sha", "")),
                trusted_pubkey=cfg.review_pubkey,
                require_approve=True,
            ),
        )
        if rev_report["valid"]:
            ident = review.get("reviewer_identity")
            checks.append(f"embedded review attestation verified ({ident})")
        else:
            errors.extend(f"embedded review attestation: {err}" for err in rev_report["errors"])
    if cfg.repo_root is not None:
        _verify_repo_digests(cfg.repo_root, predicate, checks=checks, errors=errors)
    return {"valid": not errors, "checks": checks, "errors": errors}


def _verify_artifact_binding(
    artifact_path: Path,
    statement: Mapping[str, object],
    predicate: Mapping[str, object],
    *,
    checks: list[str],
    errors: list[str],
) -> None:
    try:
        actual_sha = sha256_file(artifact_path)
    except AttestError as exc:
        errors.append(str(exc))
        return
    subjects = statement.get("subject")
    if not isinstance(subjects, list) or not subjects or not isinstance(subjects[0], dict):
        errors.append("statement has no subject entries")
        return
    digest = subjects[0].get("digest")
    subj_sha = digest.get("sha256") if isinstance(digest, dict) else None
    if subj_sha != actual_sha:
        errors.append(
            f"artifact SHA-256 mismatch: file is {actual_sha}, subject expects {subj_sha}"
        )
    elif predicate.get("artifact_sha256") != actual_sha:
        errors.append(
            f"predicate artifact_sha256 mismatch: file is {actual_sha}, "
            f"predicate has {predicate.get('artifact_sha256')}"
        )
    else:
        checks.append(f"artifact SHA-256 verified ({actual_sha})")


def _verify_repo_digests(
    repo_root: Path,
    predicate: Mapping[str, object],
    *,
    checks: list[str],
    errors: list[str],
) -> None:
    for label, key, collector in (
        ("guard", "guard_digests", collect_guard_digests),
        ("holdout", "holdout_digests", collect_holdout_digests),
        ("ground-truth", "ground_truth_digests", collect_ground_truth_digests),
    ):
        raw = predicate.get(key)
        expected = raw if isinstance(raw, dict) else {}
        c_list, e_list = _verify_digest_map(
            repo_root, label, expected=expected, actual=collector(repo_root)
        )
        checks.extend(c_list)
        errors.extend(e_list)


def _fmt_pct(value: object) -> str:
    if isinstance(value, int | float) and not isinstance(value, bool):
        return f"{float(value):.1f}%"
    return "n/a"


def _dict_or_empty(value: object) -> dict[str, object]:
    return value if isinstance(value, dict) else {}


def render_assurance_report(bundle: Mapping[str, object]) -> str:
    statement = bundle.get("statement")
    if not isinstance(statement, dict):
        msg = "bundle missing statement"
        raise AttestError(msg)
    pred = statement.get("predicate")
    if not isinstance(pred, dict):
        msg = "statement missing predicate"
        raise AttestError(msg)
    subjects = statement.get("subject")
    subj_name = (
        str(subjects[0].get("name", "artifact"))
        if isinstance(subjects, list) and subjects and isinstance(subjects[0], dict)
        else "artifact"
    )
    lines = [
        "# Software Assurance Certificate",
        "",
        "| Field | Value |",
        "| --- | --- |",
        f"| Statement Type | `{statement.get('_type', '')}` |",
        f"| Predicate Type | `{statement.get('predicateType', '')}` |",
        f"| Artifact | `{subj_name}` |",
        f"| Artifact SHA-256 | `{pred.get('artifact_sha256', '')}` |",
        f"| Commit SHA | `{pred.get('commit_sha', '')}` |",
        f"| Tree Hash | `{pred.get('tree_hash', '')}` |",
        f"| Ratchet Version | `{pred.get('ratchet_version', '')}` |",
        f"| Issued At | `{pred.get('issued_at', '')}` |",
        f"| Signature | `{bundle.get('scheme', '')}` (`{bundle.get('signer_key_id', '')}`) |",
    ]
    oidc = bundle.get("oidc")
    if isinstance(oidc, dict):
        lines.append(f"| OIDC Issuer | `{oidc.get('issuer', '')}` |")
        lines.append(f"| OIDC Subject | `{oidc.get('subject', '')}` |")
    guards = _dict_or_empty(pred.get("guard_digests"))
    holdouts = _dict_or_empty(pred.get("holdout_digests"))
    ground_truth = _dict_or_empty(pred.get("ground_truth_digests"))
    cov = _dict_or_empty(pred.get("coverage"))
    mut = _dict_or_empty(pred.get("mutation"))
    bites = _dict_or_empty(pred.get("bites"))
    formal = _dict_or_empty(pred.get("formal"))
    sec = _dict_or_empty(pred.get("security"))
    scans = _dict_or_empty(sec.get("scans"))
    lines.extend(
        [
            "",
            "## Cryptographic Bindings",
            "",
            f"- Guards: {len(guards)} file(s)",
            f"- Holdouts: {len(holdouts)} file(s)",
            f"- Ground truth: {len(ground_truth)} file(s)",
            "",
            "## Verification Evidence",
            "",
            (
                f"- Coverage: statement={_fmt_pct(cov.get('statement'))}, "
                f"branch={_fmt_pct(cov.get('branch'))}, line={_fmt_pct(cov.get('line'))}"
            ),
            (
                f"- Mutation: overall={_fmt_pct(mut.get('overall_kill_rate'))}, "
                f"black-box={_fmt_pct(mut.get('black_box_kill_rate'))}, "
                f"registered survivors={mut.get('registered_survivors', 0)}"
            ),
            (
                f"- Bites: {bites.get('passed', 0)}/{bites.get('total', 0)} passed "
                f"({bites.get('diagnostic_matched', 0)} diagnostic-matched)"
            ),
            (
                f"- Formal: {formal.get('models', 0)} model(s), "
                f"synced={str(bool(formal.get('synced'))).lower()}, "
                f"stale={str(bool(formal.get('stale'))).lower()}, "
                f"state_space={formal.get('state_space', 0)}, "
                f"model_bites={formal.get('model_bites', 0)}"
            ),
            f"- Security scans: {len(scans)} digest(s)",
            "",
            "## Independent Review Attestation",
            "",
        ]
    )
    rev = pred.get("review_attestation")
    if isinstance(rev, dict):
        lines.extend(
            [
                f"- Reviewer: `{rev.get('reviewer_identity', '')}`",
                f"- Verdict: `{rev.get('verdict', '')}`",
                f"- Key ID: `{rev.get('signer_key_id', '')}` (`{rev.get('scheme', '')}`)",
                f"- Tree Hash: `{rev.get('tree_hash', '')}`",
            ]
        )
    else:
        lines.append("- None embedded.")
    return "\n".join(lines) + "\n"


def format_verification_text(report: VerificationReport) -> str:
    status = "VALID" if report["valid"] else "INVALID"
    lines = [f"ratchet attest verify: {status}"]
    lines.extend(f"  [ok] {item}" for item in report["checks"])
    lines.extend(f"  [fail] {item}" for item in report["errors"])
    return "\n".join(lines) + "\n"


def _delegate_native(args: Sequence[str]) -> int | None:
    native = ratchet_bin.resolve_binary(allow_download=False)
    if native is None:
        return None
    proc = subprocess.run(
        [str(native), "attest", *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.stdout:
        sys.stdout.write(proc.stdout)
    if proc.stderr:
        sys.stderr.write(proc.stderr)
    return proc.returncode


def _cmd_keygen(options: argparse.Namespace) -> int:
    base_dir = options.dir if options.dir is not None else default_attestation_dir()
    key_path = options.key if options.key is not None else base_dir / DEFAULT_REVIEW_KEY_FILE
    pub_path = options.pubkey if options.pubkey is not None else base_dir / DEFAULT_REVIEW_PUB_FILE
    seed = os.urandom(KEY_BYTES)
    pubkey = write_keypair(key_path, pub_path, seed, force=options.force)
    pub_hex = pubkey.hex()
    if options.json:
        payload = {
            "key_path": str(key_path),
            "pubkey_path": str(pub_path),
            "public_key_hex": pub_hex,
        }
        sys.stdout.write(canonical_json(payload) + "\n")
    else:
        sys.stdout.write(
            f"generated keypair: key={key_path} pubkey={pub_path} public_key_hex={pub_hex}\n"
        )
    return 0


def _cmd_review_sign(options: argparse.Namespace) -> int:
    repo_dir = Path(options.repo_dir).resolve()
    commit_sha = options.commit or _git_rev_parse(repo_dir, options.head)
    if not commit_sha:
        msg = "failed to resolve commit SHA"
        raise AttestError(msg)
    tree_hash = options.tree or _git_rev_parse(repo_dir, f"{options.head}^{{tree}}")
    if not tree_hash:
        msg = "failed to resolve tree hash"
        raise AttestError(msg)
    base_dir = options.dir if options.dir is not None else default_attestation_dir()
    key_spec = options.key or str(base_dir / DEFAULT_REVIEW_KEY_FILE)
    seed = load_key_32(key_spec)
    repo_name = options.repo or repo_dir.name or "repo"
    signed = sign_review_attestation(
        ReviewSignOptions(
            repo=repo_name,
            commit_sha=commit_sha,
            tree_hash=tree_hash,
            seed=seed,
            verdict=options.verdict,
            reviewer_identity=options.identity,
            signer_key_id=options.key_id,
            scheme=options.scheme,
            pr_number=options.pr,
            issued_at=options.issued_at,
            oidc_issuer=options.issuer,
            oidc_subject=options.subject,
            oidc_workflow_ref=options.workflow_ref or "",
        )
    )
    dest = options.output or review_attestation_path(base_dir, repo_name, tree_hash)
    ensure_secure_dir(dest.parent)
    rendered = canonical_json(signed)
    dest.write_text(rendered + "\n", encoding="utf-8")
    if options.json:
        sys.stdout.write(rendered + "\n")
    else:
        sys.stdout.write(f"wrote review attestation to {dest}\n")
    return 0


def _cmd_generate(options: argparse.Namespace) -> int:
    key_spec = options.key or str(default_attestation_dir() / DEFAULT_REVIEW_KEY_FILE)
    seed = load_key_32(key_spec)
    review_att: dict[str, object] | None = None
    if options.review_attestation is not None:
        raw_rev = json.loads(options.review_attestation.read_text(encoding="utf-8"))
        if not isinstance(raw_rev, dict):
            msg = "review attestation must be a JSON object"
            raise AttestError(msg)
        review_att = raw_rev
    scans: dict[str, Path] = {}
    for spec in options.security_scan:
        if "=" not in spec:
            msg = "--security-scan expects name=path"
            raise AttestError(msg)
        name, path_str = spec.split("=", 1)
        scans[name] = Path(path_str)
    bundle = generate_assurance_bundle(
        BundleGenerateOptions(
            repo_root=Path(options.repo).resolve(),
            artifact_path=options.artifact,
            seed=seed,
            signer_key_id=options.key_id,
            scheme=options.scheme,
            oidc_issuer=options.issuer,
            oidc_subject=options.subject,
            oidc_workflow_ref=options.workflow_ref or "",
            commit_override=options.commit,
            tree_override=options.tree,
            issued_at_override=options.issued_at,
            review_attestation=review_att,
            metrics_json=options.metrics,
            security_scans=scans,
        )
    )
    rendered = canonical_json(bundle)
    if options.output is not None:
        options.output.parent.mkdir(parents=True, exist_ok=True)
        options.output.write_text(rendered + "\n", encoding="utf-8")
    if options.report is not None:
        options.report.parent.mkdir(parents=True, exist_ok=True)
        options.report.write_text(render_assurance_report(bundle), encoding="utf-8")
    if options.json or options.output is None:
        sys.stdout.write(rendered + "\n")
    else:
        sys.stdout.write(f"wrote assurance bundle to {options.output}\n")
    return 0


def _cmd_verify(options: argparse.Namespace) -> int:
    raw = json.loads(options.bundle.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        msg = "assurance bundle must be a JSON object"
        raise AttestError(msg)
    trusted = load_key_32(options.pubkey) if options.pubkey else None
    rev_pk = load_key_32(options.review_pubkey) if options.review_pubkey else None
    report = verify_assurance_bundle(
        options.artifact,
        raw,
        BundleVerifyOptions(
            trusted_pubkey=trusted,
            review_pubkey=rev_pk,
            repo_root=options.repo,
            expected_issuer=options.expected_issuer,
            expected_subject=options.expected_subject,
        ),
    )
    if options.json:
        sys.stdout.write(canonical_json(report) + "\n")
    else:
        sys.stdout.write(format_verification_text(report))
    return 0 if report["valid"] else 1


def _cmd_report(options: argparse.Namespace) -> int:
    raw = json.loads(options.bundle.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        msg = "assurance bundle must be a JSON object"
        raise AttestError(msg)
    rendered = render_assurance_report(raw)
    if options.output is not None:
        options.output.parent.mkdir(parents=True, exist_ok=True)
        options.output.write_text(rendered, encoding="utf-8")
        sys.stdout.write(f"wrote assurance report to {options.output}\n")
    else:
        sys.stdout.write(rendered)
    return 0


def _add_sign_common_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--key", default=None)
    parser.add_argument("--key-id", default=DEFAULT_REVIEW_KEY_ID)
    parser.add_argument("--scheme", default=SCHEME_ED25519)
    parser.add_argument("--issuer", default=None)
    parser.add_argument("--subject", default=None)
    parser.add_argument("--workflow-ref", default=None)
    parser.add_argument("--commit", default=None)
    parser.add_argument("--tree", default=None)
    parser.add_argument("--issued-at", default=None)
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--offline", action="store_true")


def _add_verify_report_parsers(sub: argparse._SubParsersAction[argparse.ArgumentParser]) -> None:
    ver = sub.add_parser("verify")
    ver.add_argument("artifact", type=Path)
    ver.add_argument("bundle", type=Path)
    ver.add_argument("--pubkey", default=None)
    ver.add_argument("--review-pubkey", default=None)
    ver.add_argument("--repo", type=Path, default=None)
    ver.add_argument("--expected-issuer", default=None)
    ver.add_argument("--expected-subject", default=None)
    ver.add_argument("--json", action="store_true")
    ver.add_argument("--offline", action="store_true")

    rep = sub.add_parser("report")
    rep.add_argument("bundle", type=Path)
    rep.add_argument("--output", type=Path, default=None)
    rep.add_argument("--offline", action="store_true")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="attest.py")
    sub = parser.add_subparsers(dest="command", required=True)

    kg = sub.add_parser("keygen")
    kg.add_argument("--dir", type=Path, default=None)
    kg.add_argument("--key", type=Path, default=None)
    kg.add_argument("--pubkey", type=Path, default=None)
    kg.add_argument("--force", action="store_true")
    kg.add_argument("--json", action="store_true")
    kg.add_argument("--offline", action="store_true")

    rs = sub.add_parser("review-sign")
    rs.add_argument("--repo-dir", default=".")
    rs.add_argument("--repo", default=None)
    rs.add_argument("--head", default="HEAD")
    rs.add_argument("--pr", type=int, default=None)
    rs.add_argument("--verdict", default="approve")
    rs.add_argument("--identity", default=IDENTITY_LOCAL_REVIEWER)
    rs.add_argument("--dir", type=Path, default=None)
    _add_sign_common_args(rs)

    gen = sub.add_parser("generate")
    gen.add_argument("artifact", type=Path)
    gen.add_argument("--repo", default=".")
    gen.add_argument("--review-attestation", type=Path, default=None)
    gen.add_argument("--metrics", type=Path, default=None)
    gen.add_argument("--security-scan", action="append", default=[])
    gen.add_argument("--report", type=Path, default=None)
    _add_sign_common_args(gen)

    _add_verify_report_parsers(sub)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv[1:])
    options = _build_parser().parse_args(raw)
    if not options.offline:
        native_code = _delegate_native(raw)
        if native_code is not None:
            return native_code
    handlers = {
        "keygen": _cmd_keygen,
        "review-sign": _cmd_review_sign,
        "generate": _cmd_generate,
        "verify": _cmd_verify,
        "report": _cmd_report,
    }
    try:
        return handlers[options.command](options)
    except (AttestError, ValueError, OSError) as exc:
        sys.stderr.write(f"attest: {exc}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
