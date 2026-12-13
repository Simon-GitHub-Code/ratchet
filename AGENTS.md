# Ratchet

This repository holds the `ratchet` CLI, `ratchetd` daemon, and coding-agent plugin: zero-dependency Rust guard and gate engines, `hooks/ratchet-hook.sh`, workflow definitions, skills, signed stack packs, and adoption templates.

This repository follows the Ratchet method.

- **What must be true before a merge?** `ratchet`: load the `ratchet:method` skill before any work. It is the contract this file assumes: tiered deterministic gates, a ratchet that only rises, guard paths the harness protects, disputes, records and the feature pipeline. This file holds only what the method leaves to the project.

## Entry points

- `just rust-lint` — `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- `just rust-test` — `cargo test --workspace`.
- `just rust-cov` — `cargo llvm-cov --workspace --fail-under-lines 100 --show-missing-lines`.
- `just rust-build` — compiles the release binary `target/release/ratchet`.
- `just tier0` — fast static shape checks (`lint`, `types`, `leaks`, `validate`, `parse-workflow`, `parse-adapters`).
- `just check` — runs `tier0_gates` and `tier1_gates` (`test`, `conformance-self-test`, `lowered-smoke`, `bite`) using the compiled `ratchet` binary.
- `just conformance-self-test` — runs `ratchet self-check`, `ratchet gate pins`, and `ratchet adopt` + `ratchet conformance` on a clean repo.
- `just bite` — runs `ratchet bite --self` to prove built-in gates bite on planted faults.
- `just lowered-smoke` — verifies `ratchet gate ratchet-lowered` passes clean and bites on lowered thresholds.

## Non-negotiable invariants

1. **100% Rust line coverage and zero external crate dependencies:** `crates/ratchet-{core,guards,cli}` must maintain 100.00% line coverage (`just rust-cov`), zero external crates, `unsafe_code = "forbid"`, and clippy `all` + `pedantic` + `unwrap_used`/`expect_used`/`panic` denied.
2. **Zero Python runtime code in `hooks/` or `scripts/`:** All runtime hooks, gates, conformance, upgrade, and CI helpers live in the compiled `ratchet` binary invoked via `hooks/ratchet-hook.sh` or directly on `PATH`.
3. **100% branch coverage on `evals/first-hour/first_hour/`:** `pyproject.toml` sets `branch = true` and `fail_under = 100` across `evals/first-hour/first_hour/`.
4. **Zero prose comments and zero unread docstrings:** `hooks/tests/test_no_prose_comments.py` fails CI on any prose comment or unread docstring across `hooks/ratchet-hook.sh`, `hooks/tests/`, `evals/first-hour/`, `workflows/`, `adapters/`, `justfile`, and `pyproject.toml`. Use `# noqa:` or `# pragma:` directives with `-- <reason>` only when strictly required.
5. **Strict static checks:** `uv run ruff check` (`select = ["ALL"]`), `uv run ruff format --check`, `uv run ty check`, and `shellcheck hooks/ratchet-hook.sh` must pass with zero diagnostics.
6. **Never push directly to `main`:** develop on a feature branch, open a pull request, and wait for full CI (`gates`, `sharded`, `coverage`, `shard-partition`, `validate`, `rust`) to pass.
7. **Releases:** bump `Cargo.toml`, `Cargo.lock`, `.claude-plugin/plugin.json`, `.claude-plugin/marketplace.json` (`ref` to `v<ver>`), `pyproject.toml`, and `uv.lock`, and add a `## <ver>` section in `CHANGELOG.md` in a release PR. Merging to `main` triggers `.github/workflows/release.yml` (driven by `ratchet release bump` and `ratchet release check`).

## Repository layout

- `crates/ratchet-core/` — zero-dependency Rust core (config, gates, runner, conformance, upgrade, adopt, shadow, packs, formal, DST, attest, daemon, TUI, telemetry, fleet, CI and pipeline engines).
- `crates/ratchet-guards/` — zero-dependency Rust PreToolUse/PostToolUse/Stop/SessionStart/SubagentStart guard engine (Claude Code, Antigravity, Codex, Grok, pi, OpenCode).
- `crates/ratchet-cli/` — `ratchet` CLI and `ratchetd` daemon binaries.
- `hooks/` — `hooks.json`, `ratchet-hook.sh` (fail-closed SHA-256 binary resolver and hook launcher), and real-binary integration tests in `hooks/tests/`.
- `packs/` — Ed25519-signed first-party stack packs and `registry.pub`.
- `skills/` — method reference (`skills/method/`), adoption templates (`skills/adopt/templates/`), and workflow skills.
- `workflows/` — feature pipeline (`pipeline.js` and Antigravity `pipeline.py` wrapper).
- `adapters/` — TypeScript guard adapters for pi and OpenCode (`hooks/ratchet-hook.sh`).
- `scripts/` — non-Python static helpers (`parse-js.mjs`, `companions.json`).
- `evals/` — empirical stance and first-hour adoption evaluations.
- `docs/adr/` — numbered Architecture Decision Records.
