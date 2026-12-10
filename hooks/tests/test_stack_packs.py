from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
from pathlib import Path

import pytest

import ratchet_bin
import stack_packs

ROOT = Path(__file__).resolve().parents[2]
PACKS_DIR = ROOT / "packs"

RFC8032_VECTORS = (
    (
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "",
        (
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        ),
    ),
    (
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        "72",
        (
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
            "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        ),
    ),
    (
        "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        "af82",
        (
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac"
            "18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"
        ),
    ),
)

ED_L = stack_packs._ED_L  # noqa: SLF001
ED_P = stack_packs._ED_P  # noqa: SLF001
ED_BASE = stack_packs._ED_BASE  # noqa: SLF001
ENCODE_POINT = stack_packs._encode_point  # noqa: SLF001
DECODE_POINT = stack_packs._decode_point  # noqa: SLF001
SCALAR_MUL = stack_packs._scalar_mul  # noqa: SLF001


def _ed25519_sign_test(seed: bytes, message: bytes) -> tuple[bytes, bytes]:
    digest = hashlib.sha512(seed).digest()
    a_bytes = bytearray(digest[:32])
    a_bytes[0] &= 248
    a_bytes[31] &= 127
    a_bytes[31] |= 64
    a_int = int.from_bytes(a_bytes, "little")
    pubkey = ENCODE_POINT(SCALAR_MUL(ED_BASE, a_int))
    r_int = int.from_bytes(hashlib.sha512(digest[32:] + message).digest(), "little") % ED_L
    r_enc = ENCODE_POINT(SCALAR_MUL(ED_BASE, r_int))
    k_int = int.from_bytes(hashlib.sha512(r_enc + pubkey + message).digest(), "little") % ED_L
    s_int = (r_int + k_int * a_int) % ED_L
    return pubkey, r_enc + s_int.to_bytes(32, "little")


def _write_signed_pack(
    reg_dir: Path,
    pack_id: str,
    seed: bytes,
    *,
    assets: dict[str, bytes] | None = None,
) -> tuple[Path, bytes]:
    pack_dir = reg_dir / pack_id
    pack_dir.mkdir(parents=True, exist_ok=True)
    asset_map = assets or {}
    asset_line = f"assets = {json.dumps(sorted(asset_map))}\n" if asset_map else ""
    pack_toml = (
        f'[pack]\nid = "{pack_id}"\nversion = "1.0.0"\nschema_version = 1\n'
        f'description = "Test pack {pack_id}"\ndetect_files = ["{pack_id}.marker"]\n'
        f'detect_lockfiles = ["{pack_id}.lock"]\n{asset_line}\n'
        '[[gate]]\nname = "lint"\nquestion = "Lint?"\ntier = "0"\n'
        'command = "run-lint"\ntool = "linter"\n'
    )
    pack_bytes = pack_toml.encode("utf-8")
    (pack_dir / stack_packs.PACK_FILENAME).write_bytes(pack_bytes)
    files = {stack_packs.PACK_FILENAME: hashlib.sha256(pack_bytes).hexdigest()}
    for rel, content in asset_map.items():
        dest = pack_dir / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(content)
        files[rel] = hashlib.sha256(content).hexdigest()
    digest = stack_packs.compute_canonical_digest(pack_id, "1.0.0", files)
    pubkey, sig_bytes = _ed25519_sign_test(seed, digest)
    sig_payload = {
        "schema_version": 1,
        "pack_id": pack_id,
        "pack_version": "1.0.0",
        "algorithm": stack_packs.SIGNATURE_ALGORITHM,
        "key_id": "test-key",
        "files": files,
        "canonical_digest": digest.hex(),
        "signature": sig_bytes.hex(),
    }
    (pack_dir / stack_packs.SIGNATURE_FILENAME).write_text(
        json.dumps(sig_payload, indent=2) + "\n", encoding="utf-8"
    )
    (reg_dir / stack_packs.REGISTRY_PUBKEY_FILENAME).write_text(
        pubkey.hex() + "\n", encoding="utf-8"
    )
    reg_payload = {
        "schema_version": 1,
        "key_id": "test-key",
        "public_key": pubkey.hex(),
        "packs": [
            {
                "id": pack_id,
                "version": "1.0.0",
                "path": pack_id,
                "description": f"Test pack {pack_id}",
                "detect_files": [f"{pack_id}.marker"],
                "detect_lockfiles": [f"{pack_id}.lock"],
                "pack_sha256": files[stack_packs.PACK_FILENAME],
                "canonical_digest": digest.hex(),
            }
        ],
    }
    (reg_dir / stack_packs.REGISTRY_FILENAME).write_text(
        json.dumps(reg_payload, indent=2) + "\n", encoding="utf-8"
    )
    return pack_dir, pubkey


def test_ed25519_matches_rfc8032_vectors_and_rejects_invalid_inputs() -> None:
    for pk_hex, msg_hex, sig_hex in RFC8032_VECTORS:
        pk = bytes.fromhex(pk_hex)
        msg = bytes.fromhex(msg_hex)
        sig = bytes.fromhex(sig_hex)
        assert stack_packs.verify_ed25519(pk, msg, sig) is True
        assert stack_packs.verify_ed25519(pk, msg + b"\x01", sig) is False
        tampered = bytes([sig[0] ^ 1, *sig[1:]])
        assert stack_packs.verify_ed25519(pk, msg, tampered) is False

    pk = bytes.fromhex(RFC8032_VECTORS[0][0])
    sig = bytes.fromhex(RFC8032_VECTORS[0][2])
    assert stack_packs.verify_ed25519(b"short", b"", sig) is False
    assert stack_packs.verify_ed25519(pk, b"", b"short") is False
    assert DECODE_POINT(b"short") is None

    bad_s = sig[:32] + ED_L.to_bytes(32, "little")
    assert stack_packs.verify_ed25519(pk, b"", bad_s) is False

    p_bytes = ED_P.to_bytes(32, "little")
    assert stack_packs.verify_ed25519(p_bytes, b"", sig) is False
    assert stack_packs.verify_ed25519(pk, b"", p_bytes + sig[32:]) is False

    neg_zero = bytearray(32)
    neg_zero[0] = 1
    neg_zero[31] = 0x80
    assert DECODE_POINT(bytes(neg_zero)) is None

    not_on_curve = bytearray(32)
    not_on_curve[0] = 2
    assert DECODE_POINT(bytes(not_on_curve)) is None

    sqrt_i_y = bytearray(32)
    sqrt_i_y[0] = 3
    assert DECODE_POINT(bytes(sqrt_i_y)) is not None


def test_first_party_registry_verifies_offline_and_detects_all_four_stacks(
    tmp_path: Path,
) -> None:
    packs = stack_packs.list_packs(PACKS_DIR, use_binary=False)
    ids = {vp.manifest.pack_id for vp in packs}
    assert ids == {"go", "python-uv", "rust-cargo", "ts-pnpm"}
    expected_gates = {"format", "lint", "types", "test", "coverage", "persistence", "wire-compat"}
    for vp in packs:
        gate_names = {str(g["name"]) for g in vp.manifest.gates}
        assert expected_gates <= gate_names
        assert vp.manifest.triggers
        assert vp.manifest.bites

    cases = [
        ("rust-repo", ["Cargo.toml", "Cargo.lock"], "rust-cargo"),
        ("py-repo", ["pyproject.toml", "uv.lock"], "python-uv"),
        ("ts-repo", ["package.json", "tsconfig.json", "pnpm-lock.yaml"], "ts-pnpm"),
        ("go-repo", ["go.mod", "go.sum"], "go"),
    ]
    for folder, markers, expected_id in cases:
        repo = tmp_path / folder
        repo.mkdir()
        for name in markers:
            (repo / name).write_text("", encoding="utf-8")
        found = stack_packs.detect_packs(repo, PACKS_DIR, use_binary=False)
        assert [m.pack.manifest.pack_id for m in found] == [expected_id]

    multi = tmp_path / "multi"
    multi.mkdir()
    (multi / "Cargo.toml").write_text("", encoding="utf-8")
    (multi / "Cargo.lock").write_text("", encoding="utf-8")
    (multi / "go.mod").write_text("", encoding="utf-8")
    matched_multi = stack_packs.detect_packs(multi, PACKS_DIR, use_binary=False)
    assert [m.pack.manifest.pack_id for m in matched_multi] == ["rust-cargo", "go"]

    unlisted = tmp_path / "unlisted"
    unlisted.mkdir()
    (unlisted / "mix.exs").write_text("", encoding="utf-8")
    assert stack_packs.detect_packs(unlisted, PACKS_DIR, use_binary=False) == ()


def test_tampering_and_missing_artifacts_fail_closed(tmp_path: Path) -> None:
    seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    reg = tmp_path / "packs"
    pack_dir, pubkey = _write_signed_pack(reg, "sample", seed, assets={"assets/a.txt": b"ok"})

    verified = stack_packs.verify_pack(pack_dir, use_binary=False)
    assert verified.manifest.pack_id == "sample"

    (pack_dir / "assets/a.txt").write_bytes(b"tampered")
    with pytest.raises(stack_packs.PackVerificationError, match="SHA-256"):
        stack_packs.verify_pack_offline(pack_dir, pubkey)
    (pack_dir / "assets/a.txt").write_bytes(b"ok")

    (pack_dir / "assets/a.txt").unlink()
    with pytest.raises(stack_packs.PackVerificationError, match="cannot read signed file"):
        stack_packs.verify_pack_offline(pack_dir, pubkey)
    (pack_dir / "assets/a.txt").write_bytes(b"ok")

    orig_pack = (pack_dir / stack_packs.PACK_FILENAME).read_bytes()
    (pack_dir / stack_packs.PACK_FILENAME).write_bytes(orig_pack + b"\n")
    with pytest.raises(stack_packs.PackVerificationError, match="checksum mismatch"):
        stack_packs.verify_pack_offline(pack_dir, pubkey)
    (pack_dir / stack_packs.PACK_FILENAME).write_bytes(orig_pack)

    wrong_pk = bytes([pubkey[0] ^ 0xFF, *pubkey[1:]])
    with pytest.raises(stack_packs.PackVerificationError, match="Ed25519"):
        stack_packs.verify_pack_offline(pack_dir, wrong_pk)

    sig_path = pack_dir / stack_packs.SIGNATURE_FILENAME
    orig_sig = sig_path.read_text(encoding="utf-8")
    for field, value, pattern in (
        ("canonical_digest", "00" * 32, "canonical digest"),
        ("pack_id", "other", "identity mismatch"),
        (
            "files",
            {stack_packs.PACK_FILENAME: json.loads(orig_sig)["files"][stack_packs.PACK_FILENAME]},
            "signed file set",
        ),
        ("files", {}, "missing pack.toml"),
    ):
        sig_obj = json.loads(orig_sig)
        sig_obj[field] = value
        sig_path.write_text(json.dumps(sig_obj), encoding="utf-8")
        with pytest.raises(stack_packs.PackVerificationError, match=pattern):
            stack_packs.verify_pack_offline(pack_dir, pubkey)

    sig_path.unlink()
    with pytest.raises(stack_packs.PackVerificationError, match="missing signature"):
        stack_packs.verify_pack_offline(pack_dir, pubkey)
    sig_path.write_text(orig_sig, encoding="utf-8")

    with pytest.raises(stack_packs.PackVerificationError, match="cannot read"):
        stack_packs.verify_pack_offline(tmp_path / "missing", pubkey)


def test_bad_utf8_pack_fails_closed(tmp_path: Path) -> None:
    seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pubkey, _ = _ed25519_sign_test(seed, b"")
    bad_utf8 = tmp_path / "bad-utf8"
    bad_utf8.mkdir()
    (bad_utf8 / stack_packs.PACK_FILENAME).write_bytes(b"\xff\xfe")
    bad_sig = {
        "schema_version": 1,
        "pack_id": "a",
        "pack_version": "1",
        "algorithm": stack_packs.SIGNATURE_ALGORITHM,
        "key_id": "k",
        "files": {stack_packs.PACK_FILENAME: hashlib.sha256(b"\xff\xfe").hexdigest()},
        "canonical_digest": "00" * 32,
        "signature": "00" * 64,
    }
    (bad_utf8 / stack_packs.SIGNATURE_FILENAME).write_text(json.dumps(bad_sig), encoding="utf-8")
    with pytest.raises(stack_packs.PackVerificationError, match="UTF-8"):
        stack_packs.verify_pack_offline(bad_utf8, pubkey)


def _base_pack(extra_pack: str = "", extra_top: str = "", gate_block: str | None = None) -> str:
    gate = (
        '[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\ncommand = "c"\ntool = "t"\n'
        if gate_block is None
        else gate_block
    )
    return (
        f'{extra_top}[pack]\nid = "a"\nversion = "1"\nschema_version = 1\n'
        f'description = "d"\ndetect_files = ["a"]\n{extra_pack}\n{gate}'
    )


def test_pack_toml_and_signature_parsers_reject_invalid_inputs() -> None:
    dup_gate = (
        '[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\ncommand = "c"\ntool = "t"\n'
        '[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\ncommand = "c"\ntool = "t"\n'
    )
    bad_tier = '[[gate]]\nname = "g"\nquestion = "q"\ntier = "9"\ncommand = "c"\ntool = "t"\n'
    bad_tomls = [
        "bad =",
        "[extra]\na = 1\n",
        '[[gate]]\nname = "a"\n',
        '[pack]\nid = "a"\nversion = "1"\nschema_version = 2\ndescription = "d"\n',
        '[pack]\nid = "a"\nversion = "1"\nschema_version = true\ndescription = "d"\n',
        _base_pack(extra_pack='assets = ["../x"]'),
        _base_pack(extra_pack='assets = ["/x"]'),
        _base_pack(gate_block=""),
        _base_pack(extra_top="gate = [1]\n", gate_block=""),
        _base_pack(gate_block=dup_gate),
        _base_pack(gate_block=bad_tier),
        _base_pack(extra_top="trigger = [1]\n"),
        _base_pack(extra_top="helpers = 1\n"),
        _base_pack() + "\n[helpers]\nformal = 1\n",
        (
            '[pack]\nid = " "\nversion = "1"\nschema_version = 1\ndescription = "d"\n'
            'detect_files = ["a"]\n[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\n'
            'command = "c"\ntool = "t"\n'
        ),
        (
            '[pack]\nid = "a"\nversion = "1"\nschema_version = 1\ndescription = "d"\n'
            '[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\ncommand = "c"\ntool = "t"\n'
        ),
        (
            '[pack]\nid = "a"\nversion = "1"\nschema_version = 1\ndescription = "d"\n'
            'detect_files = []\n[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\n'
            'command = "c"\ntool = "t"\n'
        ),
        (
            '[pack]\nid = "a"\nversion = "1"\nschema_version = 1\ndescription = "d"\n'
            'detect_files = [1]\n[[gate]]\nname = "g"\nquestion = "q"\ntier = "0"\n'
            'command = "c"\ntool = "t"\n'
        ),
    ]
    for src in bad_tomls:
        with pytest.raises(stack_packs.PackVerificationError):
            stack_packs.parse_pack_toml(src)

    bad_sigs = [
        "{",
        "[]",
        '{"schema_version": 2}',
        '{"schema_version": 1, "algorithm": "rsa"}',
        '{"schema_version": 1, "algorithm": "ed25519-sha256", "files": []}',
        '{"schema_version": 1, "algorithm": "ed25519-sha256", "files": {"a": "zz"}}',
        json.dumps(
            {
                "schema_version": 1,
                "algorithm": "ed25519-sha256",
                "files": {"a": "zz" * 32},
            }
        ),
    ]
    for src in bad_sigs:
        with pytest.raises(stack_packs.PackVerificationError):
            stack_packs._parse_signature_json(src)  # noqa: SLF001


def test_registry_validation_and_helper_branches(tmp_path: Path) -> None:
    z32 = "00" * 32
    bad_regs = [
        "{",
        "[]",
        '{"schema_version": 2}',
        json.dumps({"schema_version": 1, "key_id": "k", "public_key": z32, "packs": {}}),
        json.dumps({"schema_version": 1, "key_id": "k", "public_key": z32, "packs": [1]}),
        json.dumps(
            {
                "schema_version": 1,
                "key_id": "k",
                "public_key": z32,
                "packs": [
                    {
                        "id": "a",
                        "version": "1",
                        "path": "../bad",
                        "description": "d",
                        "detect_files": [],
                        "detect_lockfiles": [],
                        "pack_sha256": z32,
                        "canonical_digest": z32,
                    }
                ],
            }
        ),
    ]
    for src in bad_regs:
        with pytest.raises(stack_packs.PackVerificationError):
            stack_packs.parse_registry_json(src)

    with pytest.raises(stack_packs.PackVerificationError, match="cannot read public key"):
        stack_packs.load_pubkey(tmp_path / "nope.pub")

    fake_manifest = stack_packs.PackManifest(
        pack_id="x",
        version="1",
        schema_version=1,
        description="d",
        detect_files=("a",),
        detect_lockfiles=(),
        cache_keys=(),
        junit_flags=(),
        assets=("../escape",),
        gates=(),
        triggers=(),
        bites=(),
        helpers={},
    )
    fake_sig = stack_packs.PackSignature(
        schema_version=1,
        pack_id="x",
        pack_version="1",
        algorithm=stack_packs.SIGNATURE_ALGORITHM,
        key_id="k",
        files={"../escape": z32, stack_packs.PACK_FILENAME: z32},
        canonical_digest=z32,
        signature="00" * 64,
    )
    with pytest.raises(stack_packs.PackVerificationError, match="unsafe signed file path"):
        stack_packs._verify_pack_files(tmp_path, fake_manifest, fake_sig)  # noqa: SLF001

    resolve_pub = stack_packs._resolve_pubkey_path  # noqa: SLF001
    assert resolve_pub(tmp_path / "p", tmp_path / "explicit.pub", None) == tmp_path / "explicit.pub"
    assert (
        resolve_pub(tmp_path / "p", None, tmp_path / "reg")
        == tmp_path / "reg" / stack_packs.REGISTRY_PUBKEY_FILENAME
    )
    assert (
        resolve_pub(tmp_path / "p", None, None)
        == stack_packs.DEFAULT_REGISTRY_DIR / stack_packs.REGISTRY_PUBKEY_FILENAME
    )

    seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    reg = tmp_path / "reg2"
    _write_signed_pack(reg, "sample", seed)
    wrong_pub = tmp_path / "wrong.pub"
    wrong_pub.write_text("11" * 32 + "\n", encoding="utf-8")
    with pytest.raises(stack_packs.PackVerificationError, match="public_key"):
        stack_packs.load_registry(reg, pubkey_path=wrong_pub, use_binary=False)

    reg_json_path = reg / stack_packs.REGISTRY_FILENAME
    orig_reg_json = reg_json_path.read_text(encoding="utf-8")
    reg_json_path.write_text(orig_reg_json.replace('"1.0.0"', '"9.9.9"'), encoding="utf-8")
    with pytest.raises(stack_packs.PackVerificationError, match="does not match verified pack"):
        stack_packs.load_registry(reg, use_binary=False)

    reg_json_path.unlink()
    with pytest.raises(stack_packs.PackVerificationError, match="cannot read"):
        stack_packs.load_registry(reg, use_binary=False)


def test_native_binary_delegation_and_cli_subcommands(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    reg_copy = tmp_path / "packs"
    shutil.copytree(PACKS_DIR, reg_copy)

    release_bin = ROOT / "target/release/ratchet"
    if release_bin.is_file():
        monkeypatch.setenv("RATCHET_BIN", str(release_bin))
        verified = stack_packs.verify_pack(reg_copy / "rust-cargo", use_binary=True)
        assert verified.manifest.pack_id == "rust-cargo"

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: Path("/fake/ratchet"))
    monkeypatch.setattr(
        subprocess,
        "run",
        lambda *_a, **_kw: subprocess.CompletedProcess([], 0, stdout="verified\n", stderr=""),
    )
    assert stack_packs.verify_pack(reg_copy / "go", use_binary=True).manifest.pack_id == "go"

    monkeypatch.setattr(
        subprocess,
        "run",
        lambda *_a, **_kw: subprocess.CompletedProcess([], 1, stdout="", stderr="forged sig"),
    )
    with pytest.raises(stack_packs.PackVerificationError, match="forged sig"):
        stack_packs.verify_pack(reg_copy / "go", use_binary=True)

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    assert stack_packs.verify_pack(reg_copy / "go", use_binary=True).manifest.pack_id == "go"

    reg_s = str(reg_copy)
    assert stack_packs.main(["stack_packs.py", "list", "--registry", reg_s, "--offline"]) == 0
    assert "rust-cargo" in capsys.readouterr().out

    assert (
        stack_packs.main(["stack_packs.py", "list", "--registry", reg_s, "--offline", "--json"])
        == 0
    )
    assert len(json.loads(capsys.readouterr().out)["packs"]) == 4

    assert (
        stack_packs.main(["stack_packs.py", "verify", "go", "--registry", reg_s, "--offline"]) == 0
    )
    assert "verified go@" in capsys.readouterr().out

    assert (
        stack_packs.main(["stack_packs.py", "verify", str(reg_copy / "go"), "--offline", "--json"])
        == 0
    )
    assert json.loads(capsys.readouterr().out)["verified"] is True

    repo = tmp_path / "repo"
    repo.mkdir()
    repo_s = str(repo)
    assert (
        stack_packs.main(
            ["stack_packs.py", "detect", "--repo", repo_s, "--registry", reg_s, "--offline"]
        )
        == 0
    )
    assert "fallback: llm-research" in capsys.readouterr().out

    assert (
        stack_packs.main(
            [
                "stack_packs.py",
                "detect",
                "--repo",
                repo_s,
                "--registry",
                reg_s,
                "--offline",
                "--json",
            ]
        )
        == 0
    )
    assert json.loads(capsys.readouterr().out)["fallback"] == "llm-research"

    (repo / "go.mod").write_text("module example\n", encoding="utf-8")
    assert (
        stack_packs.main(
            ["stack_packs.py", "detect", "--repo", repo_s, "--registry", reg_s, "--offline"]
        )
        == 0
    )
    assert "go 1.0.0" in capsys.readouterr().out

    assert (
        stack_packs.main(
            [
                "stack_packs.py",
                "detect",
                "--repo",
                repo_s,
                "--registry",
                reg_s,
                "--offline",
                "--json",
            ]
        )
        == 0
    )
    assert json.loads(capsys.readouterr().out)["matched"][0]["id"] == "go"

    assert (
        stack_packs.main(["stack_packs.py", "verify", "missing", "--registry", reg_s, "--offline"])
        == 1
    )
    assert "stack-packs:" in capsys.readouterr().err
