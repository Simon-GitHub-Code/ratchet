from __future__ import annotations

import json
import os
import stat
import subprocess
from pathlib import Path

import pytest

import attest
import merge_ready
import ratchet_bin
import ratchet_run
from ratchet_guards.hook import local_guard
from ratchet_guards.hook import run as run_guard
from tests.repos import commit, git, repository, write

ROOT = Path(__file__).resolve().parents[2]
MANIFEST_TEMPLATE = (ROOT / "skills/adopt/templates/guards/manifest.toml").read_text(
    encoding="utf-8"
)


def _native_bin() -> Path | None:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured and Path(configured).is_file():
        return Path(configured)
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    return None


def test_ed25519_matches_rfc_8032_vectors_and_rejects_invalid_inputs() -> None:
    vectors = (
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            (
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
                "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
            ),
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "72",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            (
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
                "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
            ),
        ),
        (
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "af82",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            (
                "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac"
                "18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"
            ),
        ),
    )
    for seed_hex, msg_hex, want_pk, want_sig in vectors:
        seed = bytes.fromhex(seed_hex)
        msg = bytes.fromhex(msg_hex)
        pk = attest.ed25519_public_key(seed)
        assert pk.hex() == want_pk
        sig = attest.ed25519_sign(seed, msg)
        assert sig.hex() == want_sig
        assert attest.ed25519_verify(pk, msg, sig) is True
        assert attest.ed25519_verify(pk, msg + b"\x01", sig) is False

    with pytest.raises(attest.AttestError, match="32 bytes"):
        attest.ed25519_public_key(b"short")
    with pytest.raises(attest.AttestError, match="32 bytes"):
        attest.ed25519_sign(b"short", b"msg")

    seed = bytes.fromhex(vectors[0][0])
    pk = attest.ed25519_public_key(seed)
    sig = attest.ed25519_sign(seed, b"hello")
    assert attest.ed25519_verify(b"short", b"hello", sig) is False
    assert attest.ed25519_verify(pk, b"hello", b"short") is False

    l_bytes = attest._ED_L.to_bytes(32, "little")  # noqa: SLF001 # -- RFC 8032 boundary vector
    assert attest.ed25519_verify(pk, b"hello", sig[:32] + l_bytes) is False
    p_bytes = attest._ED_P.to_bytes(32, "little")  # noqa: SLF001 # -- field prime boundary
    assert attest.ed25519_verify(p_bytes, b"hello", sig) is False
    assert attest.ed25519_verify(pk, b"hello", p_bytes + sig[32:]) is False
    assert attest._point_decompress(b"short") is None  # noqa: SLF001 # -- short point check
    zero_neg = bytearray(32)
    zero_neg[0] = 1
    zero_neg[31] = 0x80
    assert attest._point_decompress(bytes(zero_neg)) is None  # noqa: SLF001 # -- zero negative x
    not_on_curve = bytearray(32)
    not_on_curve[0] = 2
    assert attest._point_decompress(bytes(not_on_curve)) is None  # noqa: SLF001 # -- non-residue
    sqrt_branch = bytearray(32)
    sqrt_branch[0] = 3
    assert attest._point_decompress(bytes(sqrt_branch)) is not None  # noqa: SLF001 # -- sqrt(-1)


def test_canonical_json_key_permissions_and_helpers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rendered = attest.canonical_json(
        {"z": [True, False, None, 1, 2.5, float("nan"), -0.0, "hi"], "a": 0}
    )
    assert rendered == '{"a":0,"z":[true,false,null,1,2.5,0,0,"hi"]}'
    with pytest.raises(attest.AttestError, match="unsupported JSON type"):
        attest.canonical_json(object())

    with pytest.raises(attest.AttestError, match="I/O error"):
        attest.sha256_file(tmp_path / "missing.bin")

    monkeypatch.setenv("RATCHET_ATTESTATION_DIR", str(tmp_path / "env-att"))
    assert attest.default_attestation_dir() == tmp_path / "env-att"
    monkeypatch.delenv("RATCHET_ATTESTATION_DIR", raising=False)
    assert attest.default_attestation_dir() == Path.home() / ".ratchet" / "attestations"

    assert attest.sanitize_repo_segment("org/my repo!") == "org-my-repo"
    assert attest.sanitize_repo_segment("...") == "repo"
    assert attest.review_attestation_path(tmp_path, "demo", "abc") == (
        tmp_path / "demo" / "abc.sig.json"
    )

    seed = b"\x05" * 32
    key_dir = tmp_path / "secure"
    key_path = key_dir / "reviewer.key"
    pub_path = key_dir / "reviewer.pub"
    pk = attest.write_keypair(key_path, pub_path, seed)
    assert stat.S_IMODE(key_dir.stat().st_mode) == 0o700
    assert stat.S_IMODE(key_path.stat().st_mode) == 0o600
    assert attest.load_key_32(str(key_path)) == seed
    assert attest.load_key_32(pk.hex()) == pk
    with pytest.raises(attest.AttestError, match="already exists"):
        attest.write_keypair(key_path, pub_path, seed)
    assert attest.write_keypair(key_path, pub_path, seed, force=True) == pk
    with pytest.raises(attest.AttestError, match="invalid hex"):
        attest.load_key_32("zzzz")
    with pytest.raises(attest.AttestError, match="expected 32"):
        attest.load_key_32("0102")


def test_review_attestation_sign_verify_and_fail_closed_paths() -> None:
    seed = b"\x07" * 32
    pk = attest.ed25519_public_key(seed)
    other_pk = attest.ed25519_public_key(b"\x09" * 32)
    base_opts = attest.ReviewSignOptions(
        repo="demo",
        commit_sha="a" * 40,
        tree_hash="b" * 40,
        seed=seed,
        verdict="approve",
        pr_number=42,
        issued_at="2026-12-10T19:00:00Z",
    )
    att = attest.sign_review_attestation(base_opts)
    ok = attest.verify_review_attestation(
        att,
        attest.ReviewVerifyOptions(
            expected_tree_hash="b" * 40,
            expected_commit_sha="a" * 40,
            trusted_pubkey=pk,
            require_approve=True,
        ),
    )
    assert ok["valid"] is True
    assert "VALID" in attest.format_verification_text(ok)

    untrusted = attest.verify_review_attestation(
        att, attest.ReviewVerifyOptions(trusted_pubkey=other_pk)
    )
    assert untrusted["valid"] is False
    assert "INVALID" in attest.format_verification_text(untrusted)

    bad_opts = attest.ReviewVerifyOptions(
        expected_tree_hash="wrong",
        expected_commit_sha="wrong",
        require_approve=True,
    )
    assert (
        attest.verify_review_attestation({**att, "verdict": "reject"}, bad_opts)["valid"] is False
    )
    for bad_att in (
        {**att, "version": 99, "verdict": "maybe"},
        {**att, "scheme": "rsa"},
        {**att, "public_key_hex": 123},
        {**att, "public_key_hex": "zz"},
        {**att, "signature_hex": "0102"},
        {**att, "signature_hex": "00" * 64},
        {k: v for k, v in att.items() if k != "repo"},
    ):
        assert attest.verify_review_attestation(bad_att)["valid"] is False

    for bad_sign in (
        attest.ReviewSignOptions("r", "c", "t", seed, verdict="bad"),
        attest.ReviewSignOptions("r", "c", "t", seed, scheme="bad"),
        attest.ReviewSignOptions("r", "c", "t", seed, scheme=attest.SCHEME_SIGSTORE_OIDC),
        attest.ReviewSignOptions(
            "r", "c", "t", seed, scheme=attest.SCHEME_SIGSTORE_OIDC, oidc_issuer="https://iss"
        ),
    ):
        with pytest.raises(attest.AttestError):
            attest.sign_review_attestation(bad_sign)


def test_review_attestation_oidc_envelope_verification() -> None:
    seed = b"\x07" * 32
    pk = attest.ed25519_public_key(seed)
    oidc_att = attest.sign_review_attestation(
        attest.ReviewSignOptions(
            repo="demo",
            commit_sha="a" * 40,
            tree_hash="b" * 40,
            seed=seed,
            scheme=attest.SCHEME_SIGSTORE_OIDC,
            reviewer_identity=attest.IDENTITY_GITHUB_ACTIONS,
            oidc_issuer="https://token.actions.githubusercontent.com",
            oidc_subject="repo:o/r:ref:refs/heads/main",
            oidc_workflow_ref="wf",
        )
    )
    valid_opts = attest.ReviewVerifyOptions(
        trusted_pubkey=pk,
        expected_issuer="https://token.actions.githubusercontent.com",
        expected_subject="repo:o/r:ref:refs/heads/main",
    )
    assert attest.verify_review_attestation(oidc_att, valid_opts)["valid"] is True
    assert attest.verify_review_attestation(oidc_att)["valid"] is False

    pk_opts = attest.ReviewVerifyOptions(trusted_pubkey=pk)
    for bad_oidc in (
        None,
        {"issuer": "", "subject": "s", "payload_sha256": "x"},
        {"issuer": "i", "subject": "", "payload_sha256": "x"},
        {"issuer": "i", "subject": "s", "payload_sha256": "wrong"},
    ):
        assert (
            attest.verify_review_attestation({**oidc_att, "oidc": bad_oidc}, pk_opts)["valid"]
            is False
        )
    assert (
        attest.verify_review_attestation(
            oidc_att, attest.ReviewVerifyOptions(trusted_pubkey=pk, expected_issuer="https://wrong")
        )["valid"]
        is False
    )
    assert (
        attest.verify_review_attestation(
            oidc_att, attest.ReviewVerifyOptions(trusted_pubkey=pk, expected_subject="wrong")
        )["valid"]
        is False
    )


def _build_demo_repo(tmp_path: Path) -> Path:
    return repository(
        tmp_path / "demo",
        {
            "guards/manifest.toml": MANIFEST_TEMPLATE,
            "quality/thresholds.toml": "[coverage]\nstatement = 100.0\nbranch = 100.0\n",
            "quality/mutation-register.toml": '[[survivor]]\nid = "s1"\n',
            "quality/bites.toml": '[[bite]]\ngate = "lint"\nname = "b1"\n',
            ".ratchet/holdout-lock.json": '{"active":true}\n',
            ".ratchet/holdout/spec.lock.json": '{"v":1}\n',
            ".ratchet/holdout/notes.txt": "ignored\n",
            ".ratchet/security/scan.json": '{"ok":true}\n',
            "tests/ground-truth/v1.json": '{"a":1}\n',
            "tests/ground-truth/sub/v2.json": '{"b":2}\n',
            "docs/model/m.tla": "---- MODULE m ----\n",
            "src/app.py": "VALUE = 1\n",
        },
    )


def test_assurance_bundle_cli_generate_verify_tamper_and_report(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = _build_demo_repo(tmp_path)
    artifact = tmp_path / "release.tar.gz"
    artifact.write_bytes(b"release-v1")
    extra_scan = tmp_path / "sbom.json"
    extra_scan.write_text('{"bom":1}\n', encoding="utf-8")
    metrics = tmp_path / "metrics.json"
    metrics.write_text(
        json.dumps(
            {
                "coverage": {"statement": 100, "branch": 99.5, "line": 100},
                "mutation": {
                    "overall_kill_rate": 96.0,
                    "black_box_kill_rate": 91.0,
                    "registered_survivors": 1,
                },
                "bites": {"total": 4, "passed": 4, "diagnostic_matched": 4},
                "formal": {
                    "models": 2,
                    "synced": True,
                    "stale": False,
                    "state_space": 2048,
                    "model_bites": 2,
                },
            }
        ),
        encoding="utf-8",
    )

    att_dir = tmp_path / "att"
    assert attest.main(["attest.py", "keygen", "--dir", str(att_dir), "--offline"]) == 0
    assert "generated keypair:" in capsys.readouterr().out
    kg_cmd = ["attest.py", "keygen", "--dir", str(att_dir), "--force", "--json", "--offline"]
    assert attest.main(kg_cmd) == 0
    kg_json = json.loads(capsys.readouterr().out)
    key_path, pub_path = Path(kg_json["key_path"]), Path(kg_json["pubkey_path"])

    rev_out = tmp_path / "review.sig.json"
    rev_args = ["attest.py", "review-sign", "--repo-dir", str(repo), "--dir", str(att_dir)]
    assert attest.main([*rev_args, "--output", str(rev_out), "--json", "--offline"]) == 0
    assert '"verdict":"approve"' in capsys.readouterr().out
    assert attest.main([*rev_args, "--offline"]) == 0
    assert "wrote review attestation" in capsys.readouterr().out

    bundle_out = tmp_path / "bundle.json"
    report_out = tmp_path / "report.md"
    gen_cmd = [
        "attest.py",
        "generate",
        str(artifact),
        "--repo",
        str(repo),
        "--key",
        str(key_path),
        "--review-attestation",
        str(rev_out),
        "--metrics",
        str(metrics),
        "--security-scan",
        f"sbom={extra_scan}",
        "--output",
        str(bundle_out),
        "--report",
        str(report_out),
        "--offline",
    ]
    assert attest.main(gen_cmd) == 0
    assert "wrote assurance bundle" in capsys.readouterr().out
    assert "# Software Assurance Certificate" in report_out.read_text(encoding="utf-8")

    ver_cmd = [
        "attest.py",
        "verify",
        str(artifact),
        str(bundle_out),
        "--pubkey",
        str(pub_path),
        "--review-pubkey",
        str(pub_path),
        "--repo",
        str(repo),
        "--json",
        "--offline",
    ]
    assert attest.main(ver_cmd) == 0
    assert json.loads(capsys.readouterr().out)["valid"] is True

    rep2 = tmp_path / "rep2.md"
    assert attest.main(["attest.py", "report", str(bundle_out), "--offline"]) == 0
    assert "# Software Assurance Certificate" in capsys.readouterr().out
    assert (
        attest.main(["attest.py", "report", str(bundle_out), "--output", str(rep2), "--offline"])
        == 0
    )
    assert "wrote assurance report" in capsys.readouterr().out

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    assert attest.main(["attest.py", "report", str(bundle_out)]) == 0
    assert "# Software Assurance Certificate" in capsys.readouterr().out
    assert "attest" in ratchet_run.REGISTRY


def test_assurance_bundle_cli_tamper_fails_closed(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = _build_demo_repo(tmp_path)
    artifact = tmp_path / "release.tar.gz"
    artifact.write_bytes(b"release-v1")
    key_path, pub_path = tmp_path / "k.key", tmp_path / "k.pub"
    attest.write_keypair(key_path, pub_path, b"\x04" * 32)
    bundle_out = tmp_path / "bundle.json"
    assert (
        attest.main(
            [
                "attest.py",
                "generate",
                str(artifact),
                "--repo",
                str(repo),
                "--key",
                str(key_path),
                "--output",
                str(bundle_out),
                "--offline",
            ]
        )
        == 0
    )
    capsys.readouterr()

    artifact.write_bytes(b"release-v2")
    assert (
        attest.main(
            [
                "attest.py",
                "verify",
                str(artifact),
                str(bundle_out),
                "--pubkey",
                str(pub_path),
                "--offline",
            ]
        )
        == 1
    )
    assert "artifact SHA-256 mismatch" in capsys.readouterr().out
    artifact.write_bytes(b"release-v1")

    write(repo, ".ratchet/holdout/spec.lock.json", '{"v":999}\n')
    assert (
        attest.main(
            [
                "attest.py",
                "verify",
                str(artifact),
                str(bundle_out),
                "--pubkey",
                str(pub_path),
                "--repo",
                str(repo),
                "--offline",
            ]
        )
        == 1
    )
    assert "holdout digest mismatch" in capsys.readouterr().out


def test_assurance_bundle_oidc_edge_and_error_cases(tmp_path: Path) -> None:
    repo = _build_demo_repo(tmp_path)
    artifact = tmp_path / "release.tar.gz"
    artifact.write_bytes(b"release-v1")
    seed = b"\x04" * 32
    pub_bytes = attest.ed25519_public_key(seed)
    key_path = tmp_path / "k.key"
    attest.write_keypair(key_path, tmp_path / "k.pub", seed)

    bundle = attest.generate_assurance_bundle(
        attest.BundleGenerateOptions(repo_root=repo, artifact_path=artifact, seed=seed)
    )
    write(repo, "tests/ground-truth/extra.json", "{}\n")
    assert (
        attest.verify_assurance_bundle(
            artifact, bundle, attest.BundleVerifyOptions(repo_root=repo)
        )["valid"]
        is False
    )
    (repo / "tests/ground-truth/extra.json").unlink()
    (repo / "tests/ground-truth/v1.json").unlink()
    assert (
        attest.verify_assurance_bundle(
            artifact, bundle, attest.BundleVerifyOptions(repo_root=repo)
        )["valid"]
        is False
    )
    write(repo, "tests/ground-truth/v1.json", '{"a":1}\n')

    oidc_bundle = attest.generate_assurance_bundle(
        attest.BundleGenerateOptions(
            repo_root=repo,
            artifact_path=artifact,
            seed=seed,
            scheme=attest.SCHEME_SIGSTORE_OIDC,
            oidc_issuer="https://token.actions.githubusercontent.com",
            oidc_subject="repo:o/r:ref:refs/tags/v1",
            oidc_workflow_ref="wf",
        )
    )
    assert "OIDC Issuer" in attest.render_assurance_report(oidc_bundle)
    oidc_verify = attest.BundleVerifyOptions(
        trusted_pubkey=pub_bytes,
        expected_issuer="https://token.actions.githubusercontent.com",
        expected_subject="repo:o/r:ref:refs/tags/v1",
    )
    assert attest.verify_assurance_bundle(artifact, oidc_bundle, oidc_verify)["valid"] is True
    assert attest.verify_assurance_bundle(artifact, oidc_bundle)["valid"] is False
    assert (
        attest.verify_assurance_bundle(
            artifact,
            {**oidc_bundle, "oidc": None},
            attest.BundleVerifyOptions(trusted_pubkey=pub_bytes),
        )["valid"]
        is False
    )

    no_subj = json.loads(json.dumps(bundle))
    no_subj["statement"]["subject"] = []
    bad_pred = json.loads(json.dumps(bundle))
    bad_pred["statement"]["predicate"]["artifact_sha256"] = "00"
    for bad_bun in (
        {"envelope_type": "bad"},
        {
            "envelope_type": "bad",
            "scheme": "bad",
            "statement": {"_type": "bad", "predicateType": "bad"},
        },
        {**bundle, "public_key_hex": "zz"},
        {**bundle, "signature_hex": "zz"},
        {**bundle, "signature_hex": "00" * 64},
        no_subj,
        bad_pred,
    ):
        assert attest.verify_assurance_bundle(artifact, bad_bun)["valid"] is False
    assert attest.verify_assurance_bundle(tmp_path / "missing.bin", bundle)["valid"] is False

    wrong_pk = attest.ed25519_public_key(b"\x01" * 32)
    rev = attest.sign_review_attestation(attest.ReviewSignOptions("demo", "a" * 40, "b" * 40, seed))
    with_rev = attest.generate_assurance_bundle(
        attest.BundleGenerateOptions(
            repo_root=repo, artifact_path=artifact, seed=seed, review_attestation=rev
        )
    )
    assert (
        attest.verify_assurance_bundle(
            artifact,
            with_rev,
            attest.BundleVerifyOptions(trusted_pubkey=wrong_pk, review_pubkey=wrong_pk),
        )["valid"]
        is False
    )

    with pytest.raises(attest.AttestError, match="statement"):
        attest.render_assurance_report({})
    with pytest.raises(attest.AttestError, match="predicate"):
        attest.render_assurance_report({"statement": {}})


def test_assurance_bundle_generation_and_cli_errors(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = _build_demo_repo(tmp_path)
    artifact = tmp_path / "release.tar.gz"
    artifact.write_bytes(b"release-v1")
    seed = b"\x04" * 32
    key_path = tmp_path / "k.key"
    attest.write_keypair(key_path, tmp_path / "k.pub", seed)

    bad_toml = tmp_path / "bad-toml-repo/quality/thresholds.toml"
    bad_toml.parent.mkdir(parents=True)
    bad_toml.write_text("[broken\n", encoding="utf-8")
    assert attest._read_toml_safe(bad_toml) == {}  # noqa: SLF001 # -- malformed TOML fallback
    assert attest._read_toml_safe(tmp_path / "missing.toml") == {}  # noqa: SLF001 # -- missing TOML

    bad_metrics = tmp_path / "bad_metrics.json"
    bad_metrics.write_text("not-json", encoding="utf-8")
    for bad_gen in (
        attest.BundleGenerateOptions(repo, artifact, seed, scheme="bad"),
        attest.BundleGenerateOptions(tmp_path, artifact, seed),
        attest.BundleGenerateOptions(tmp_path, artifact, seed, commit_override="abc"),
        attest.BundleGenerateOptions(repo, artifact, seed, metrics_json=bad_metrics),
        attest.BundleGenerateOptions(repo, artifact, seed, scheme=attest.SCHEME_SIGSTORE_OIDC),
        attest.BundleGenerateOptions(
            repo, artifact, seed, scheme=attest.SCHEME_SIGSTORE_OIDC, oidc_issuer="https://iss"
        ),
    ):
        with pytest.raises(attest.AttestError):
            attest.generate_assurance_bundle(bad_gen)

    list_json = tmp_path / "list.json"
    list_json.write_text("[]", encoding="utf-8")
    gen_prefix = ["attest.py", "generate", str(artifact), "--key", str(key_path)]
    for bad_argv in (
        ["attest.py", "review-sign", "--repo-dir", str(tmp_path), "--offline"],
        ["attest.py", "review-sign", "--repo-dir", str(tmp_path), "--commit", "abc", "--offline"],
        [*gen_prefix, "--review-attestation", str(list_json), "--offline"],
        [*gen_prefix, "--security-scan", "noeq", "--offline"],
        ["attest.py", "verify", str(artifact), str(list_json), "--offline"],
        ["attest.py", "report", str(list_json), "--offline"],
    ):
        assert attest.main(bad_argv) == 1
        assert "attest:" in capsys.readouterr().err

    assert attest.collect_holdout_digests(tmp_path) == {}
    assert attest.collect_ground_truth_digests(tmp_path) == {}
    assert attest._collect_repo_metrics(tmp_path)["formal"]["models"] == 0  # noqa: SLF001 # -- empty repo metrics
    empty_metrics = tmp_path / "empty_metrics.json"
    empty_metrics.write_text("{}", encoding="utf-8")
    for extra_metrics in (list_json, empty_metrics):
        assert attest.generate_assurance_bundle(
            attest.BundleGenerateOptions(repo, artifact, seed, metrics_json=extra_metrics)
        )
    assert attest.main([*gen_prefix, "--repo", str(repo), "--offline"]) == 0
    assert "ratchet-assurance-bundle/v1" in capsys.readouterr().out


def test_cross_language_rust_and_python_ed25519_sign_and_verify(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_bin = _native_bin()
    if os.environ.get("RATCHET_REQUIRE_RUST_PARITY") == "1":
        assert rust_bin is not None, "RATCHET_REQUIRE_RUST_PARITY=1 requires compiled ratchet bin"
    if rust_bin is None:
        pytest.skip("native ratchet binary not built")

    repo = _build_demo_repo(tmp_path)
    artifact = tmp_path / "release.bin"
    artifact.write_bytes(b"cross-language-payload-v1")
    key_dir = tmp_path / "keys"
    key_path, pub_path = key_dir / "reviewer.key", key_dir / "reviewer.pub"
    rust_bundle, rust_rev = tmp_path / "rust-bundle.json", tmp_path / "rust-rev.sig.json"

    for cmd in (
        [str(rust_bin), "attest", "keygen", "--dir", str(key_dir)],
        [
            str(rust_bin),
            "attest",
            "review-sign",
            "--repo-dir",
            str(repo),
            "--key",
            str(key_path),
            "--output",
            str(rust_rev),
        ],
        [
            str(rust_bin),
            "attest",
            "generate",
            str(artifact),
            "--repo",
            str(repo),
            "--key",
            str(key_path),
            "--review-attestation",
            str(rust_rev),
            "--output",
            str(rust_bundle),
        ],
    ):
        subprocess.run(cmd, check=True, capture_output=True, text=True)  # noqa: S603 # -- fixed bin

    assert (
        attest.main(
            [
                "attest.py",
                "verify",
                str(artifact),
                str(rust_bundle),
                "--pubkey",
                str(pub_path),
                "--review-pubkey",
                str(pub_path),
                "--repo",
                str(repo),
                "--offline",
            ]
        )
        == 0
    )
    assert "VALID" in capsys.readouterr().out

    py_bundle, py_rev = tmp_path / "py-bundle.json", tmp_path / "py-rev.sig.json"
    assert (
        attest.main(
            [
                "attest.py",
                "review-sign",
                "--repo-dir",
                str(repo),
                "--key",
                str(key_path),
                "--output",
                str(py_rev),
                "--offline",
            ]
        )
        == 0
    )
    assert (
        attest.main(
            [
                "attest.py",
                "generate",
                str(artifact),
                "--repo",
                str(repo),
                "--key",
                str(key_path),
                "--review-attestation",
                str(py_rev),
                "--output",
                str(py_bundle),
                "--offline",
            ]
        )
        == 0
    )
    capsys.readouterr()
    rust_verify = subprocess.run(  # noqa: S603 # -- fixed local binary argv
        [
            str(rust_bin),
            "attest",
            "verify",
            str(artifact),
            str(py_bundle),
            "--pubkey",
            str(pub_path),
            "--review-pubkey",
            str(pub_path),
            "--repo",
            str(repo),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert rust_verify.returncode == 0, rust_verify.stdout + rust_verify.stderr
    assert "VALID" in rust_verify.stdout

    monkeypatch.setenv("RATCHET_BIN", str(rust_bin))
    assert (
        attest.main(
            ["attest.py", "verify", str(artifact), str(py_bundle), "--pubkey", str(pub_path)]
        )
        == 0
    )
    assert "VALID" in capsys.readouterr().out
    assert attest.main(["attest.py", "verify", str(artifact), str(tmp_path / "missing.json")]) == 1
    assert capsys.readouterr().err


def _make_merge_ready_attest_repo(tmp_path: Path) -> Path:
    binding = "# Binding\n\n- Default branch: `main`\n- Life events: none\n"
    cfg = (
        '[project]\nname = "mr-repo"\nschema_version = 1\n\n[review_attestation]\nrequired = true\n'
    )
    repo = repository(
        tmp_path / "mr-repo",
        {
            "guards/manifest.toml": MANIFEST_TEMPLATE,
            "docs/process/binding.md": binding,
            "ratchet.toml": cfg,
            "src/a.py": "X = 1\n",
        },
    )
    git(repo, "checkout", "-q", "-b", "feat/att")
    write(repo, "src/b.py", "Y = 2\n")
    commit(repo, "feat(core): add b")
    verdict = {"slug": "att", "verdict": "approve", "unresolved": [], "openQuestions": []}
    merge_ready.write_record(repo, json.dumps(verdict))
    commit(repo, "docs(core): record verdict")
    return repo


def test_merge_ready_attestation_verification_and_guard_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = _make_merge_ready_attest_repo(tmp_path)
    att_dir = tmp_path / "att-store"
    monkeypatch.setenv("RATCHET_ATTESTATION_DIR", str(att_dir))
    seed = b"\x0b" * 32
    key_path = att_dir / attest.DEFAULT_REVIEW_KEY_FILE
    pub_path = att_dir / attest.DEFAULT_REVIEW_PUB_FILE
    attest.write_keypair(key_path, pub_path, seed)

    sign_cmd = [
        "attest.py",
        "review-sign",
        "--repo-dir",
        str(repo),
        "--dir",
        str(att_dir),
        "--offline",
    ]
    assert attest.main(sign_cmd) == 0
    capsys.readouterr()

    mr_cmd = [
        "merge_ready.py",
        "--root",
        str(repo),
        "--base",
        "main",
        "--head",
        "HEAD",
        "--attestation-dir",
        str(att_dir),
    ]
    assert merge_ready.main(mr_cmd) == 0
    assert capsys.readouterr().out.startswith("merge: agent")

    bad_json, list_json = tmp_path / "bad.json", tmp_path / "list.json"
    bad_json.write_text("not-json", encoding="utf-8")
    list_json.write_text("[]", encoding="utf-8")
    tree_sha = (merge_ready.git(repo, "rev-parse", "HEAD^{tree}") or "").strip()
    att_file = attest.review_attestation_path(att_dir, "mr-repo", tree_sha)
    wrong_pk = attest.ed25519_public_key(b"\x0c" * 32).hex()

    for asked in (
        merge_ready.Asked(attestation=tmp_path / "nope.json", require_attestation=True),
        merge_ready.Asked(attestation=bad_json),
        merge_ready.Asked(attestation=list_json),
        merge_ready.Asked(attestation=att_file, attestation_pubkey="badhex"),
        merge_ready.Asked(attestation=att_file, attestation_pubkey=wrong_pk),
    ):
        assert any(
            r.code == "review-attestation"
            for r in merge_ready.judge(repo, "main", "HEAD", asked=asked)
        )

    pub_path.unlink()
    no_pk_asked = merge_ready.Asked(attestation=att_file, attestation_dir=att_dir)
    assert any(
        "no trusted reviewer public key" in r.text
        for r in merge_ready.judge(repo, "main", "HEAD", asked=no_pk_asked)
    )


def test_merge_ready_attestation_config_and_guard_env_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = _make_merge_ready_attest_repo(tmp_path)
    head_sha = (merge_ready.git(repo, "rev-parse", "HEAD") or "").strip()
    monkeypatch.setattr(merge_ready, "git", lambda *_a, **_kw: None)
    change = merge_ready.Change(repo, "main", "main", head_sha, ())
    assert any(
        "tree hash" in r.text
        for r in merge_ready.attestation_reasons(
            change, merge_ready.Asked(require_attestation=True)
        )
    )
    monkeypatch.undo()

    bad_toml_repo = repository(
        tmp_path / "bad-toml-mr",
        {"guards/manifest.toml": MANIFEST_TEMPLATE, "ratchet.toml": "[broken\n"},
    )
    bad_change = merge_ready.Change(bad_toml_repo, "main", "main", "main", ())
    assert merge_ready._review_attestation_config(bad_change) == (False, None, None, None)  # noqa: SLF001 # -- malformed TOML

    no_sec_repo = repository(
        tmp_path / "no-sec-mr",
        {
            "guards/manifest.toml": MANIFEST_TEMPLATE,
            "ratchet.toml": '[project]\nname = "no-sec"\nschema_version = 1\n',
        },
    )
    no_sec_change = merge_ready.Change(no_sec_repo, "main", "main", "main", ())
    assert merge_ready._review_attestation_config(no_sec_change) == (False, None, None, "no-sec")  # noqa: SLF001 # -- no section

    att_dir = tmp_path / "att-env-lock"
    monkeypatch.setenv("RATCHET_ATTESTATION_DIR", str(att_dir))
    payload = json.dumps(
        {
            "tool_name": "Write",
            "tool_input": {"file_path": str(att_dir / "forged.sig.json"), "content": "{}"},
            "cwd": str(repo),
        }
    )
    assert "[ratchet:attestation-lock]" in run_guard(payload, lambda: local_guard(repo))
    monkeypatch.setenv("RATCHET_ATTESTATION_DIR", "/")
    home_payload = json.dumps(
        {
            "tool_name": "Write",
            "tool_input": {
                "file_path": str(Path.home() / ".ratchet/attestations/demo/x.sig.json"),
                "content": "{}",
            },
            "cwd": str(repo),
        }
    )
    assert "[ratchet:attestation-lock]" in run_guard(home_payload, lambda: local_guard(repo))


def test_attest_native_delegation_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake_bin = tmp_path / "fake-ratchet"
    monkeypatch.setattr(attest.ratchet_bin, "resolve_binary", lambda **_kw: fake_bin)
    outcomes = [
        subprocess.CompletedProcess([str(fake_bin)], 0, stdout="delegated ok\n", stderr=""),
        subprocess.CompletedProcess([str(fake_bin)], 1, stdout="", stderr="delegated err\n"),
    ]
    calls: list[list[str]] = []

    def fake_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(cmd)
        return outcomes.pop(0)

    monkeypatch.setattr(attest.subprocess, "run", fake_run)
    assert attest.main(["attest.py", "keygen", "--dir", str(tmp_path)]) == 0
    captured = capsys.readouterr()
    assert captured.out == "delegated ok\n"
    assert captured.err == ""
    assert calls[0][0:2] == [str(fake_bin), "attest"]

    assert attest.main(["attest.py", "keygen", "--dir", str(tmp_path)]) == 1
    captured = capsys.readouterr()
    assert captured.out == ""
    assert captured.err == "delegated err\n"
