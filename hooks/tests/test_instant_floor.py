from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

import instant_floor
import ratchet_bin
import ratchet_run
import stack_packs

ROOT = Path(__file__).resolve().parents[2]
PACKS_DIR = ROOT / "packs"
TEST_SEED = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")

ED_L = stack_packs._ED_L  # noqa: SLF001
ED_BASE = stack_packs._ED_BASE  # noqa: SLF001
ENCODE_POINT = stack_packs._encode_point  # noqa: SLF001
SCALAR_MUL = stack_packs._scalar_mul  # noqa: SLF001


def _ed25519_sign(seed: bytes, message: bytes) -> tuple[bytes, bytes]:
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


def _write_custom_registry(reg_dir: Path, packs: dict[str, tuple[str, list[str]]]) -> None:
    entries: list[dict[str, object]] = []
    pubkey_hex = ""
    for pack_id, (pack_toml, detect_files) in packs.items():
        pack_dir = reg_dir / pack_id
        pack_dir.mkdir(parents=True, exist_ok=True)
        pack_bytes = pack_toml.encode("utf-8")
        (pack_dir / stack_packs.PACK_FILENAME).write_bytes(pack_bytes)
        pack_sha = hashlib.sha256(pack_bytes).hexdigest()
        files = {stack_packs.PACK_FILENAME: pack_sha}
        digest = stack_packs.compute_canonical_digest(pack_id, "1.0.0", files)
        pubkey, sig_bytes = _ed25519_sign(TEST_SEED, digest)
        pubkey_hex = pubkey.hex()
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
        entries.append(
            {
                "id": pack_id,
                "version": "1.0.0",
                "path": pack_id,
                "description": f"Custom pack {pack_id}",
                "detect_files": detect_files,
                "detect_lockfiles": [],
                "pack_sha256": pack_sha,
                "canonical_digest": digest.hex(),
            }
        )
    (reg_dir / stack_packs.REGISTRY_PUBKEY_FILENAME).write_text(pubkey_hex + "\n", encoding="utf-8")
    reg_payload = {
        "schema_version": 1,
        "key_id": "test-key",
        "public_key": pubkey_hex,
        "packs": entries,
    }
    (reg_dir / stack_packs.REGISTRY_FILENAME).write_text(
        json.dumps(reg_payload, indent=2) + "\n", encoding="utf-8"
    )


def _compiled_binary() -> Path | None:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured:
        candidate = Path(configured)
        if candidate.is_file():
            return candidate
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    return None


@pytest.mark.parametrize(
    ("expected_pack", "markers"),
    [
        ("python-uv", ("pyproject.toml", "uv.lock")),
        ("rust-cargo", ("Cargo.toml", "Cargo.lock")),
        ("ts-pnpm", ("package.json", "tsconfig.json", "pnpm-lock.yaml")),
        ("go", ("go.mod", "go.sum")),
    ],
)
def test_adopt_instant_floor_for_each_first_party_stack(
    tmp_path: Path, expected_pack: str, markers: tuple[str, ...]
) -> None:
    repo = tmp_path / f"repo-{expected_pack}"
    repo.mkdir()
    for marker in markers:
        (repo / marker).write_text("", encoding="utf-8")

    dry = instant_floor.adopt_instant_floor(repo, PACKS_DIR)
    assert dry.selected_pack == expected_pack
    assert dry.fallback is None
    assert dry.applied is False
    assert dry.written_paths == ()
    assert not (repo / instant_floor.CONFIG_FILENAME).exists()
    assert len(dry.toml.splitlines()) < 100
    assert "later:" not in dry.toml
    assert dry.gates == ("format", "lint", "types", "secrets", "unit")

    applied = instant_floor.adopt_instant_floor(repo, PACKS_DIR, apply=True)
    assert applied.applied is True
    assert len(applied.written_paths) == 3
    parsed = tomllib.loads((repo / instant_floor.CONFIG_FILENAME).read_text(encoding="utf-8"))
    assert parsed["project"]["application_types"] == ["code:source"]
    assert parsed["project"]["lifecycle"] == "draft"
    assert parsed["project"]["merge"] == "owner"
    assert [g["name"] for g in parsed["gate"]] == ["format", "lint", "types", "secrets", "unit"]
    assert parsed["ceilings"]["tier0_seconds"] == 60.0
    assert parsed["ceilings"]["decision_points"] == 100

    bites = tomllib.loads((repo / instant_floor.BITES_REGISTRY_REL).read_text(encoding="utf-8"))
    assert len(bites["bite"]) == 5

    with pytest.raises(instant_floor.InstantFloorError, match="--force"):
        instant_floor.adopt_instant_floor(repo, PACKS_DIR, apply=True)

    forced = instant_floor.adopt_instant_floor(
        repo, PACKS_DIR, pack_id=expected_pack, apply=True, force=True
    )
    assert forced.applied is True
    assert len(forced.written_paths) == 3


def test_adopt_unlisted_fallback_and_progressive_safeguard_materialization(
    tmp_path: Path,
) -> None:
    repo = tmp_path / "unlisted-repo"
    repo.mkdir()
    (repo / "main.zig").write_text("const x = 1;\n", encoding="utf-8")

    adopted = instant_floor.adopt_instant_floor(repo, PACKS_DIR, apply=True)
    assert adopted.selected_pack is None
    assert adopted.fallback == "stack-neutral"
    assert len(adopted.toml.splitlines()) < 100
    assert "later:" not in adopted.toml

    initial = instant_floor.materialize_safeguards(repo, PACKS_DIR)
    assert initial.added_application_types == ()
    assert initial.added_gates == ()
    assert initial.added_bites == ()

    (repo / "migrations").mkdir()
    (repo / "migrations/001_init.sql").write_text("CREATE TABLE t(id INT);\n", encoding="utf-8")
    dry = instant_floor.materialize_safeguards(repo, PACKS_DIR)
    assert dry.applied is False
    assert dry.added_application_types == ("code:stored-format",)
    assert dry.added_gates == ("persistence",)
    assert dry.added_bites == ("persistence-bite",)

    applied = instant_floor.materialize_safeguards(repo, PACKS_DIR, apply=True)
    assert applied.applied is True
    assert len(applied.written_paths) == 2

    parsed = tomllib.loads((repo / instant_floor.CONFIG_FILENAME).read_text(encoding="utf-8"))
    assert parsed["project"]["application_types"] == ["code:source", "code:stored-format"]
    assert [g["name"] for g in parsed["gate"]] == [
        "format",
        "lint",
        "types",
        "secrets",
        "unit",
        "persistence",
    ]
    assert "later:" not in (repo / instant_floor.CONFIG_FILENAME).read_text(encoding="utf-8")

    rerun = instant_floor.materialize_safeguards(repo, PACKS_DIR, apply=True)
    assert rerun.applied is False
    assert rerun.written_paths == ()


def test_safeguard_on_detected_pack_merges_only_newly_triggered_safeguards(
    tmp_path: Path,
) -> None:
    repo = tmp_path / "py-repo"
    repo.mkdir()
    (repo / "pyproject.toml").write_text('[project]\nname = "demo"\n', encoding="utf-8")
    (repo / "uv.lock").write_text("", encoding="utf-8")
    (repo / ".git").mkdir()
    (repo / ".git/HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")

    instant_floor.adopt_instant_floor(repo, PACKS_DIR, apply=True)
    assert instant_floor.materialize_safeguards(repo, PACKS_DIR).added_gates == ()

    (repo / "src/routes").mkdir(parents=True)
    (repo / "src/routes/health.py").write_text(
        "def ok() -> int:\n    return 200\n", encoding="utf-8"
    )
    ep = instant_floor.materialize_safeguards(repo, PACKS_DIR, apply=True)
    assert ep.selected_pack == "python-uv"
    assert ep.added_application_types == ("code:entry-point",)
    assert ep.added_gates == ("wire-compat",)
    assert ep.added_bites == ("wire-compat-bite",)

    ui = instant_floor.materialize_safeguards(
        repo, PACKS_DIR, pack_id="python-uv", triggers=("code:user-interface",), apply=True
    )
    assert ui.added_gates == ("ui-e2e",)

    svc = instant_floor.materialize_safeguards(
        repo, PACKS_DIR, pack_id="python-uv", triggers=("service",), apply=True
    )
    assert "test" not in svc.added_gates
    assert "wire-compat" not in svc.added_gates
    assert {"coverage", "persistence", "ssrf-envelope"} <= set(svc.added_gates)


def test_custom_packs_edge_cases_toml_rendering_and_error_paths(tmp_path: Path) -> None:
    reg = tmp_path / "custom-reg"
    mini_toml = (
        '[pack]\nid = "mini"\nversion = "1.0.0"\nschema_version = 1\n'
        'description = "Mini"\ndetect_files = ["mini.toml"]\n\n'
        '[[gate]]\nname = "lint"\nquestion = "Lint?"\ntier = "0"\n'
        'command = "echo lint"\ntool = "m"\n\n'
        '[[gate]]\nname = "unit"\nquestion = "Unit?"\ntier = "1"\n'
        'command = "echo unit"\ntool = "m"\n\n'
        '[[gate]]\nname = "custom-check"\nquestion = "Custom?"\ntier = "1"\n'
        'command = "echo custom"\ntool = "m"\n\n'
        '[[gate]]\nname = "extra-check"\nquestion = "Extra?"\ntier = "1"\n'
        'command = "echo extra"\ntool = "m"\n\n'
        '[[trigger]]\napplication_type = "code:stored-format"\n'
        'globs = ["custom-db/**"]\ngates = ["custom-check"]\n\n'
        '[[trigger]]\napplication_type = "special"\n'
        'globs = ["special/**"]\ngates = ["extra-check"]\n\n'
        '[[trigger]]\napplication_type = "noisy"\n'
        'globs = ["mini.toml"]\ngates = ["lint"]\n\n'
        '[[trigger]]\napplication_type = "code:stored-format"\n'
        'globs = ["dup/**"]\ngates = ["custom-check"]\n'
    )
    lint_only_toml = (
        '[pack]\nid = "lint-only"\nversion = "1.0.0"\nschema_version = 1\n'
        'description = "Lint only"\ndetect_files = ["lo.toml"]\n\n'
        '[[gate]]\nname = "lint"\nquestion = "Lint?"\ntier = "0"\n'
        'command = "echo lint"\ntool = "lo"\n\n'
        '[[gate]]\nname = "persistence"\nquestion = "Persist?"\ntier = "1"\n'
        'command = "echo persist"\ntool = "lo"\n\n'
        '[[bite]]\ngate = "persistence"\nname = "persist-bite"\nproof = "schema"\n'
        'expect = "FAIL"\nfault_kind = "replace_first"\ntarget_glob = "migrations/**"\n'
    )
    _write_custom_registry(
        reg,
        {
            "mini": (mini_toml, ["mini.toml"]),
            "lint-only": (lint_only_toml, ["lo.toml"]),
        },
    )

    repo = tmp_path / "custom-repo"
    repo.mkdir()
    (repo / "mini.toml").write_text("", encoding="utf-8")
    (repo / "guards").mkdir()
    (repo / instant_floor.GUARDS_MANIFEST_REL).write_text("existing = true\n", encoding="utf-8")
    (repo / "quality").mkdir()
    (repo / instant_floor.BITES_REGISTRY_REL).write_text("", encoding="utf-8")

    adopted = instant_floor.adopt_instant_floor(repo, reg, apply=True)
    assert len(adopted.written_paths) == 1

    (repo / "custom-db/sub").mkdir(parents=True)
    (repo / "custom-db/sub/a.txt").write_text("x", encoding="utf-8")
    (repo / "special").mkdir()
    (repo / "special/b.txt").write_text("y", encoding="utf-8")
    (repo / instant_floor.BITES_REGISTRY_REL).write_text("not toml = [\n", encoding="utf-8")

    sg = instant_floor.materialize_safeguards(repo, reg, apply=True)
    assert sg.added_application_types == ("code:stored-format", "special")
    assert sg.added_gates == ("custom-check", "extra-check")

    (repo / instant_floor.BITES_REGISTRY_REL).unlink()
    (repo / "clients").mkdir()
    (repo / "clients/api.txt").write_text("x", encoding="utf-8")
    sg2 = instant_floor.materialize_safeguards(repo, reg, apply=True)
    assert sg2.added_gates == ("ssrf-envelope",)

    (repo / instant_floor.BITES_REGISTRY_REL).write_text("empty = true\n", encoding="utf-8")
    type_only = instant_floor.materialize_safeguards(repo, reg, triggers=("noisy",), apply=True)
    assert len(type_only.written_paths) == 1

    lo_repo = tmp_path / "lo-repo"
    lo_repo.mkdir()
    (lo_repo / "lo.toml").write_text("", encoding="utf-8")
    lo_rep = instant_floor.adopt_instant_floor(lo_repo, reg, apply=True)
    assert lo_rep.gates == ("lint",)
    (lo_repo / instant_floor.BITES_REGISTRY_REL).write_text(
        '[[bite]]\ngate = "only-gate"\n\n'
        '[[bite]]\ngate = "persistence"\nname = "persist-bite"\n\n'
        '[[bite]]\ngate = "wire-compat"\nname = "wire-compat-bite"\n',
        encoding="utf-8",
    )
    dedup = instant_floor.materialize_safeguards(
        lo_repo, reg, triggers=("code:stored-format", "code:entry-point")
    )
    assert dedup.added_bites == ()


def test_toml_rendering_helpers(tmp_path: Path) -> None:
    reg = tmp_path / "custom-reg"
    mini_toml = (
        '[pack]\nid = "mini"\nversion = "1.0.0"\nschema_version = 1\n'
        'description = "Mini"\ndetect_files = ["mini.toml"]\n\n'
        '[[gate]]\nname = "lint"\nquestion = "Lint?"\ntier = "0"\n'
        'command = "echo lint"\ntool = "m"\n'
    )
    _write_custom_registry(reg, {"mini": (mini_toml, ["mini.toml"])})

    rendered = instant_floor._render_config_toml(  # noqa: SLF001
        {
            "project": {
                "name": "x",
                "ratchet_version": "0.1.0",
                "schema_version": 1,
                "application_types": [],
                "lifecycle": "draft",
                "merge": "owner",
                "default_branch": "main",
            },
            "gate": [{"name": "bare", "tier": "0", "command": "true"}, "ignored"],
            "ceilings": {
                "per_gate": {"lint": 10},
                "thresholds": {"coverage.core": 100},
            },
            "guard": [{"name": "g1", "paths": ["a"]}, "ignored"],
        }
    )
    assert '"coverage.core" = 100.0' in rendered
    assert "lint = 10.0" in rendered
    with pytest.raises(instant_floor.InstantFloorError, match="missing \\[project\\]"):
        instant_floor._render_config_toml({})  # noqa: SLF001
    assert instant_floor._render_config_toml(  # noqa: SLF001
        {
            "project": {
                "name": "min",
                "ratchet_version": "0.1.0",
                "schema_version": 1,
                "application_types": [],
                "lifecycle": "draft",
                "merge": "owner",
                "default_branch": "main",
            }
        }
    ).startswith("[project]\n")
    assert instant_floor._infer_project_name(Path("/")) == "project"  # noqa: SLF001
    pack = stack_packs.list_packs(reg, use_binary=False)[0]
    assert instant_floor._resolve_trigger_gates((), None) == []  # noqa: SLF001
    assert instant_floor._resolve_trigger_gates((), pack) == []  # noqa: SLF001


def test_instant_floor_error_paths(tmp_path: Path) -> None:
    reg = tmp_path / "custom-reg"
    mini_toml = (
        '[pack]\nid = "mini"\nversion = "1.0.0"\nschema_version = 1\n'
        'description = "Mini"\ndetect_files = ["mini.toml"]\n\n'
        '[[gate]]\nname = "lint"\nquestion = "Lint?"\ntier = "0"\n'
        'command = "echo lint"\ntool = "m"\n'
    )
    _write_custom_registry(reg, {"mini": (mini_toml, ["mini.toml"])})
    repo = tmp_path / "repo"
    repo.mkdir()
    (repo / "mini.toml").write_text("", encoding="utf-8")
    instant_floor.adopt_instant_floor(repo, reg, apply=True)

    no_reg = tmp_path / "no-reg"
    no_reg.mkdir()
    assert instant_floor.adopt_instant_floor(repo, no_reg).selected_pack is None
    with pytest.raises(instant_floor.InstantFloorError, match="cannot read"):
        instant_floor.adopt_instant_floor(repo, no_reg, pack_id="mini")

    bad_reg = tmp_path / "bad-reg"
    bad_reg.mkdir()
    (bad_reg / stack_packs.REGISTRY_FILENAME).write_text("{}", encoding="utf-8")
    with pytest.raises(instant_floor.InstantFloorError, match="cannot read"):
        instant_floor.adopt_instant_floor(repo, bad_reg)

    with pytest.raises(instant_floor.InstantFloorError, match="unknown stack pack"):
        instant_floor.adopt_instant_floor(repo, reg, pack_id="missing")

    with pytest.raises(instant_floor.InstantFloorError, match="unknown trigger"):
        instant_floor.materialize_safeguards(repo, reg, triggers=("code:nope",))

    with pytest.raises(instant_floor.InstantFloorError, match="cannot load"):
        instant_floor.materialize_safeguards(no_reg, reg)

    bad_cfg_dir = tmp_path / "bad-cfg"
    bad_cfg_dir.mkdir()
    (bad_cfg_dir / instant_floor.CONFIG_FILENAME).write_text("other = 1\n", encoding="utf-8")
    with pytest.raises(instant_floor.InstantFloorError, match="missing \\[project\\]"):
        instant_floor.materialize_safeguards(bad_cfg_dir, reg)

    no_gates_dir = tmp_path / "no-gates"
    no_gates_dir.mkdir()
    (no_gates_dir / instant_floor.CONFIG_FILENAME).write_text(
        '[project]\nname = "ng"\nratchet_version = "0.1.0"\nschema_version = 1\n'
        'application_types = ["code:source"]\nlifecycle = "draft"\nmerge = "owner"\n'
        'default_branch = "main"\n',
        encoding="utf-8",
    )
    ng_res = instant_floor.materialize_safeguards(
        no_gates_dir, no_reg, triggers=("code:entry-point",)
    )
    assert ng_res.added_gates == ("wire-compat",)

    write_fail_dir = tmp_path / "write-fail"
    write_fail_dir.mkdir()
    (write_fail_dir / instant_floor.CONFIG_FILENAME).mkdir()
    with pytest.raises(instant_floor.InstantFloorError, match="cannot write"):
        instant_floor.adopt_instant_floor(write_fail_dir, no_reg, apply=True, force=True)


def test_cli_offline_modes(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repo = tmp_path / "cli-repo"
    repo.mkdir()
    (repo / "go.mod").write_text("module example.com/demo\n", encoding="utf-8")

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kwargs: None)
    assert instant_floor.main(["instant_floor.py", "adopt", "--repo", str(repo)]) == 0
    assert "[project]" in capsys.readouterr().out

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "adopt",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--apply",
                "--json",
                "--offline",
            ]
        )
        == 0
    )
    adopt_json = json.loads(capsys.readouterr().out)
    assert adopt_json["selected_pack"] == "go"
    assert adopt_json["applied"] is True
    assert adopt_json["line_count"] < 100

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "adopt",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--apply",
                "--offline",
            ]
        )
        == 1
    )
    assert "--force" in capsys.readouterr().err

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "adopt",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--apply",
                "--force",
                "--offline",
            ]
        )
        == 0
    )
    assert "adopted instant floor" in capsys.readouterr().out

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "safeguard",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--offline",
            ]
        )
        == 0
    )
    assert "up to date" in capsys.readouterr().out

    (repo / "migrations").mkdir()
    (repo / "migrations/001.sql").write_text("CREATE TABLE x(id INT);\n", encoding="utf-8")
    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "safeguard",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--offline",
            ]
        )
        == 0
    )
    assert "dry-run:" in capsys.readouterr().out

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "safeguard",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--apply",
                "--json",
                "--offline",
            ]
        )
        == 0
    )
    sg_json = json.loads(capsys.readouterr().out)
    assert sg_json["applied"] is True
    assert sg_json["added_gates"] == ["persistence"]

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "safeguard",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--trigger",
                "code:entry-point",
                "--apply",
                "--offline",
            ]
        )
        == 0
    )
    sg_text = capsys.readouterr().out
    assert "explicit" in sg_text
    assert "wrote" in sg_text


def test_cli_native_delegation_and_ratchet_run_wiring(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repo = tmp_path / "delegation-repo"
    repo.mkdir()
    seen_argv: list[list[str]] = []

    def fake_run(cmd: list[str], *, check: bool = False) -> subprocess.CompletedProcess[str]:
        assert check is False
        seen_argv.append(cmd)
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kwargs: Path("/fake/ratchet"))
    monkeypatch.setattr(subprocess, "run", fake_run)
    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "adopt",
                "--repo",
                str(repo),
                "--pack",
                "go",
                "--apply",
                "--force",
                "--json",
            ]
        )
        == 0
    )
    assert seen_argv[-1][:2] == ["/fake/ratchet", "adopt"]
    assert "--pack" in seen_argv[-1]
    assert "--force" in seen_argv[-1]
    assert "--json" in seen_argv[-1]

    assert (
        instant_floor.main(
            [
                "instant_floor.py",
                "safeguard",
                "--repo",
                str(repo),
                "--registry",
                str(PACKS_DIR),
                "--trigger",
                "code:stored-format",
            ]
        )
        == 0
    )
    assert seen_argv[-1][:2] == ["/fake/ratchet", "safeguard"]
    assert "--trigger" in seen_argv[-1]
    assert "--apply" not in seen_argv[-1]

    assert "adopt-floor" in ratchet_run.COMMANDS
    assert "safeguard-materialize" in ratchet_run.COMMANDS


def test_native_binary_and_offline_python_parity(tmp_path: Path) -> None:
    native = _compiled_binary()
    if os.environ.get("RATCHET_REQUIRE_RUST_PARITY") == "1":
        assert native is not None, "RATCHET_REQUIRE_RUST_PARITY=1 requires compiled ratchet bin"
    if native is None:
        return

    rust_repo = tmp_path / "rust-bin-repo"
    py_repo = tmp_path / "py-offline-repo"
    for folder in (rust_repo, py_repo):
        folder.mkdir()
        (folder / "Cargo.toml").write_text('[package]\nname = "parity"\n', encoding="utf-8")
        (folder / "Cargo.lock").write_text("", encoding="utf-8")

    env = {**os.environ, "RATCHET_BIN": str(native)}
    rust_adopt = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [
            sys.executable,
            "-E",
            "-s",
            str(ROOT / "scripts/instant_floor.py"),
            "adopt",
            "--repo",
            str(rust_repo),
            "--registry",
            str(PACKS_DIR),
            "--apply",
            "--json",
        ],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    py_adopt = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [
            sys.executable,
            "-E",
            "-s",
            str(ROOT / "scripts/instant_floor.py"),
            "adopt",
            "--repo",
            str(py_repo),
            "--registry",
            str(PACKS_DIR),
            "--apply",
            "--json",
            "--offline",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    r_data = json.loads(rust_adopt.stdout)
    p_data = json.loads(py_adopt.stdout)
    assert r_data["selected_pack"] == p_data["selected_pack"] == "rust-cargo"
    assert r_data["gates"] == p_data["gates"]
    assert r_data["line_count"] == p_data["line_count"] < 100
    assert (rust_repo / instant_floor.GUARDS_MANIFEST_REL).read_text(encoding="utf-8") == (
        py_repo / instant_floor.GUARDS_MANIFEST_REL
    ).read_text(encoding="utf-8")
    assert (rust_repo / instant_floor.BITES_REGISTRY_REL).read_text(encoding="utf-8") == (
        py_repo / instant_floor.BITES_REGISTRY_REL
    ).read_text(encoding="utf-8")

    for folder in (rust_repo, py_repo):
        (folder / "migrations").mkdir()
        (folder / "migrations/001.sql").write_text("CREATE TABLE t(id INT);\n", encoding="utf-8")

    rust_sg = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [
            sys.executable,
            "-E",
            "-s",
            str(ROOT / "scripts/instant_floor.py"),
            "safeguard",
            "--repo",
            str(rust_repo),
            "--registry",
            str(PACKS_DIR),
            "--apply",
            "--json",
        ],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    py_sg = subprocess.run(  # noqa: S603 # -- fixed argv, no shell
        [
            sys.executable,
            "-E",
            "-s",
            str(ROOT / "scripts/instant_floor.py"),
            "safeguard",
            "--repo",
            str(py_repo),
            "--registry",
            str(PACKS_DIR),
            "--apply",
            "--json",
            "--offline",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    r_sg = json.loads(rust_sg.stdout)
    p_sg = json.loads(py_sg.stdout)
    assert (
        r_sg["added_application_types"] == p_sg["added_application_types"] == ["code:stored-format"]
    )
    assert r_sg["added_gates"] == p_sg["added_gates"] == ["persistence"]
    assert r_sg["added_bites"] == p_sg["added_bites"] == ["persistence-bite"]
