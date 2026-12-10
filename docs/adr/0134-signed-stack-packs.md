---
status: accepted
---
# Separate first-party Signed Stack Packs registry

Amends ADR 0028 and ADR 0132.

Ratchet's core method (`skills/`, `scripts/`, `hooks/`, `workflows/`) must stay strictly stack-agnostic so the method never leaks language-specific tool names into unrelated stacks (`just leaks`, `hooks/tests/test_stack_names.py`). At the same time, adopting common ecosystems (`rust-cargo`, `python-uv`, `ts-pnpm`, `go`) benefits from curated, high-assurance Tier 0-2 gate bindings, trigger globs, bite templates, cache keys, JUnit flags, and formal/browser/anti-tautology helper hooks without hand-researching boilerplate on every project.

## Decision

1. **Isolate curated stack bindings into a standalone top-level `packs/` Signed Stack Packs registry.**
   - Ship four complete, deterministically signed first-party packs: `packs/rust-cargo`, `packs/python-uv`, `packs/ts-pnpm`, and `packs/go`, indexed by `packs/registry.json` and anchored to the pinned Ed25519 public key in `packs/registry.pub`.
   - Keep zero stack-tool strings in `skills/`, `scripts/`, `hooks/`, and `workflows/`; `scripts/stack_packs.py` remains 100% stack-neutral and reads stack definitions strictly from verified pack artifacts.
   - Retain LLM-researched adoption fallback whenever `detect_packs` returns an empty match list for an unlisted ecosystem.
2. **Enforce fail-closed SHA-256 + RFC 8032 Ed25519 verification with zero external dependencies.**
   - Implement zero-dependency SHA-256, SHA-512, and RFC 8032 Ed25519 key derivation, signing, and verification in `crates/ratchet-core/src/crypto.rs`, validated against official FIPS 180-4 and RFC 8032 §7.1 test vectors.
   - Implement typed `pack.toml` (`schema_version = 1`) parsing, `pack.sig.json` attestation verification, deterministic registry indexing, and repository stack auto-detection in `crates/ratchet-core/src/packs.rs`, exposed via `ratchet pack <list|verify|detect|sign>`.
   - Verify both the SHA-256 digest of `pack.toml` (plus every declared asset) and the Ed25519 signature over the canonical digest before returning any verified pack; any tampered byte, checksum mismatch, missing signature, unsafe relative path, or invalid key fails closed.
3. **Provide a zero-dependency Python bridge (`scripts/stack_packs.py`) with offline Ed25519 parity.**
   - Delegate pack verification to the compiled `ratchet pack verify` binary when available, and perform identical pure-stdlib SHA-256 + RFC 8032 Ed25519 verification offline so environments without a compiled binary still fail closed with zero external dependencies.

## Refutation criterion

This decision is wrong if:

- any shipped file under `skills/`, `scripts/`, `hooks/`, or `workflows/` introduces a stack-tool name caught by `just leaks` or `hooks/tests/test_stack_names.py`,
- tampering with a single byte of `pack.toml`, any declared asset, `pack.sig.json`, or `registry.json` succeeds under either `ratchet pack verify` or `scripts/stack_packs.py verify`,
- an unlisted stack repository fails instead of returning an empty detection match with `llm-research` fallback,
- Rust workspace line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement/branch coverage drops below 100%, or
- any private signing key material is committed to the repository or any external runtime dependency is added to Rust or Python.

## Considered options

- **Embed stack-specific presets inside `skills/adopt/` templates or `scripts/`.** Rejected: violates ADR 0028's stack-neutral method boundary and triggers `just leaks` and `test_stack_names.py` failures whenever another language is adopted.
- **Verify packs with SHA-256 checksums only (no asymmetric signature).** Rejected: an attacker or accidental edit modifying both `pack.toml` and its checksum file would pass; Ed25519 signatures anchored to a pinned public key ensure tamper-evident provenance.
- **Depend on external Rust (`ed25519-dalek`, `sha2`) or Python (`cryptography`, `PyNaCl`) packages.** Rejected: violates Ratchet's zero-dependency invariant in both toolchains and prevents offline verification in bare Python 3.11+ environments.
