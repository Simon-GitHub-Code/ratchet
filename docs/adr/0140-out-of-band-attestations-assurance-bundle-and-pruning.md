---
status: accepted
---
# Out-of-band review attestations, customer-verifiable assurance certificates, and empirical gate catch-rate pruning

Amends ADR 0033, ADR 0132, and ADR 0138.

## Context

Three gaps limited Ratchet's trust guarantees for autonomous merges and customer-facing releases:

1. **In-band review verdicts could be forged by coding agents.** `docs/features/<slug>/verdict.json` lives inside the repository working tree, so a coding agent running with write tools could forge a clean approval before the merge judge read it.
2. **Release assurance relied on internal CI logs and self-reports.** Customers and auditors had no single cryptographically signed, offline-verifiable artifact binding a release binary to its exact commit, tree hash, guard manifest, holdout locks, ground-truth fixtures, coverage/mutation/bite/formal/security measurements, and independent review verdict.
3. **Slow gates with zero historical catches accumulated unchallenged.** While ADR 0138 introduced `per_gate_efficiency`, operators still needed p95 latency, separate failed-run vs bite-catch tallies, explicit prune/demote recommendations in `ratchet stats`, and surfaced warnings in `audit.py --area gates`.

## Decision

1. **Dual-path out-of-band signed review attestations and `[ratchet:attestation-lock]`:**
   - Define a canonical JSON `ReviewAttestation` (`version = 1`) binding `repo`, `commit_sha`, `tree_hash`, optional `pr_number`, `reviewer_identity` (`github-actions-reviewer` or `local-isolated-reviewer`), `verdict` (`approve` / `reject`), `issued_at`, `signer_key_id`, `scheme` (`ed25519` or `sigstore-oidc`), `public_key_hex`, optional `oidc` envelope, and detached `signature_hex` over canonical sorted-key JSON.
   - Store local out-of-band signing keys and verdicts under `~/.ratchet/attestations/` (`$RATCHET_ATTESTATION_DIR`) with `0o700` directory and `0o600` private-key permissions.
   - Enforce a built-in PreToolUse write-lock (`[ratchet:attestation-lock]`) in both Rust (`crates/ratchet-guards/`) and Python (`hooks/ratchet_guards/`) denying coding-agent writes, edits, patches, or shell mutations inside `~/.ratchet/attestations/**` (and `$RATCHET_ATTESTATION_DIR/**` when set) while permitting read-only inspection.
   - Add an optional `independent-review-attest` job (`attest_review` / `require_attestation` inputs, defaulting `false`) to `.github/workflows/reusable-merge.yml` so GitHub Actions evaluates PR diffs in an isolated job scope and emits signed attestations verified by `merge_ready.py`.
   - Extend `scripts/merge_ready.py` and `crates/ratchet-core/src/runner.rs` (`evaluate_merge_ready_with_options`) with `--attestation`, `--attestation-pubkey`, `--attestation-dir`, `--require-attestation`, and `[review_attestation]` in `ratchet.toml`, failing closed on any forged signature, untrusted key, tree/commit mismatch, or non-approve verdict while remaining 100% backward compatible when disabled.

2. **Customer-verifiable Software Assurance Certificate (`ratchet attest`):**
   - Implement `crates/ratchet-core/src/attest.rs` (zero external crates, reusing `crate::crypto`) and `scripts/attest.py` (stdlib-only pure-Python RFC 8032 Ed25519 + native binary delegation) with byte-for-byte cross-language canonical JSON and Ed25519 parity.
   - Emit an in-toto / SLSA v1 Statement bundle (`_type: "https://in-toto.io/Statement/v1"`, `predicateType: "https://ratchet.dev/assurance/v1"`) binding subject artifact SHA-256, `commit_sha`, `tree_hash`, `ratchet_version`, `guard_digests`, `holdout_digests`, `ground_truth_digests`, `coverage`, `mutation`, `bites`, `formal`, `security`, and optional `review_attestation`.
   - Support both `ed25519` (first-class default for local, private, and air-gapped repositories) and `sigstore-oidc` (offline-verifiable OIDC envelope requiring an explicit trust-anchor public key and failing closed on digest, issuer, subject, or signature mismatch).
   - Provide offline `verify` (recomputing artifact SHA-256 and optional `--repo` guard/holdout/ground-truth digests with zero reliance on agent self-reports) and Markdown `report` rendering.
   - Add three built-in bite proofs in `scripts/bite.py` covering forged review signatures, 1-byte tampered release artifacts, and tampered holdout digests.

3. **Empirical gate catch-rate pruning:**
   - Extend `crates/ratchet-core/src/telemetry.rs` and `scripts/fleet.py` (`ratchet stats`) to report `failed_runs`, `bite_catches`, `p95_duration_s`, and actionable `recommendation` strings per gate alongside `defects_caught`, `total_duration_s`, `mean_duration_s`, and `prune_candidate`.
   - Add `gate-efficiency` to `scripts/audit.py` (default scorecard and `--area gates`) flagging zero-catch slow gates with prune/demote recommendations.

## Considered options

- **Require online Sigstore transparency-log lookup during verification.** Rejected: breaks private, offline, and air-gapped customer environments; `ed25519` first-class keys plus offline-verifiable `sigstore-oidc` trust anchors work everywhere with zero network calls.
- **Keep review verdicts solely inside `docs/features/<slug>/verdict.json` and rely on prompt instructions.** Rejected: coding agents can edit repo files before commit; moving signing keys and verdicts out of band under a PreToolUse write-lock and verifying cryptographic signatures at merge time closes the forgery path.
- **Use third-party cryptography crates or Python packages.** Rejected: violates Ratchet's zero-dependency invariant; pure RFC 8032 Ed25519 already exists in `crates/ratchet-core/src/crypto.rs` and fits cleanly in ~70 lines of pure Python stdlib big-int arithmetic.

## Refutation criterion

This decision is wrong if:

- a coding agent can write, edit, or delete files inside `~/.ratchet/attestations/**` via `Write`, `Edit`, `MultiEdit`, `apply_patch`, or `Bash` without receiving `[ratchet:attestation-lock]` deny parity from both Rust and Python guards,
- `merge_ready.py` or `ratchet merge-ready` accepts a forged, untrusted-key, tree-mismatched, commit-mismatched, or rejected review attestation when attestation enforcement is active,
- `ratchet attest verify` or `scripts/attest.py verify` accepts a 1-byte tampered artifact, tampered holdout/guard/ground-truth digest, tampered predicate field, or missing OIDC trust anchor,
- a bundle or review attestation signed by Rust fails verification in offline Python (`scripts/attest.py --offline`) or vice versa,
- `ratchet stats` or `audit.py --area gates` fails to surface zero-catch slow gates with p95 cost and prune/demote recommendations, or
- Rust line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement/branch coverage drops below 100%.

## Consequences

- Enabling out-of-band review attestations (`--require-attestation`, `[review_attestation] required = true`, or `attest_review: true` in `reusable-merge.yml`) eliminates coding-agent forgery of review approvals while preserving 100% backward compatibility for repositories that have not opted in yet.
- Release consumers can verify a release artifact and its full Ratchet assurance evidence completely offline using either the compiled `ratchet` CLI or stdlib-only `scripts/attest.py`.
- Teams gain empirical catch-rate and p95 latency evidence in both `ratchet stats` and `audit.py --area gates` to prune or demote low-value slow gates safely.
