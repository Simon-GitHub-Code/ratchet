---
status: accepted
---
# Executable formal verification (`ratchet formal`) and Deterministic Simulation Testing (DST)

Amends ADR 0062, ADR 0111, ADR 0122, and ADR 0138.

## Context

Ratchet already tracks formal-model staleness (`scripts/formal_model.py`), enforces `code-departs-from-model` bites in `conformance.py`, and routes concurrency, parser, and state-machine risks to Tier 2 verification. Yet formal verification still carried a high setup barrier: teams had no built-in command to scaffold a declarative manifest, cache unchanged model runs by content hash, execute a lightweight state-machine checker without heavy external runtimes, enforce theorem-proof soundness (`sorry` / `admit` / unapproved `axiom` bans), or turn a failing counterexample trace directly into a visual statechart and a runnable regression test.

At the same time, scheduled jobs, async coordinators, and distributed protocols face time-dependent and fault-dependent failures—forward/backward wall-clock skew breaking leases and simulated network partitions causing split-brain dual-leader writes—that ordinary unit tests rarely reach and cannot deterministically replay.

## Decision

1. **Ship an executable, zero-dependency `ratchet formal` engine in Rust (`crates/ratchet-core/src/formal.rs`) and a stack-neutral stdlib Python bridge (`scripts/formal.py`) while preserving 100% of `scripts/formal_model.py`.**
   - `ratchet formal init`: scaffolds `formal/manifest.toml` and a starter model spec for the selected backend (`tla`/`state-machine-spec`, `quint`/`state-machine-json`, `lean`/`theorem-proof`, `bounded`/`bounded-checker`, `stateful`/`stateful-model`, or `dst`/`deterministic-sim`), refusing to overwrite existing files without `--force`.
   - `ratchet formal check`:
     - Computes a SHA-256 content-addressed cache key over model configuration, spec bytes, mirrored files, prover command, and prover version, storing results in `.ratchet/formal-cache.json` so unchanged models return `cached: true` immediately.
     - Includes a built-in zero-dependency BFS state-machine model checker (supporting declarative TOML specs and TLA-style text specs) with shortest-path counterexample discovery and `min_states` floor enforcement, plus external prover command dispatch with counterexample trace parsing.
     - Includes a fail-closed theorem-proof guard rejecting `sorry`, `admit`, and undeclared `axiom` tokens outside `allowed_axioms`, with optional differential command execution against real code.
     - Supports `--prove-bite` to verify that a planted invariant violation actually fails `ratchet formal check`, catching vacuous models.
   - `ratchet formal trace`: converts any failing counterexample trace (built-in BFS JSON, external state-machine text trace, or DST failure trace) into both a Mermaid `stateDiagram-v2` statechart and a runnable failing regression test stub.
2. **Ship Deterministic Simulation Testing (`DST`) in `crates/ratchet-core/src/dst.rs` and `scripts/dst.py` (`ratchet formal dst`).**
   - Implement a deterministic 64-bit seeded PRNG (`SplitMix64` seeding + `XorShift64*`), a `VirtualClock` separating monotonic ticks from injected forward/backward wall-clock jumps and timers, and a `FaultScheduler` simulating deterministic task interleavings, packet reordering, duplicate delivery, drops, network partitions, and crash-and-restart recovery with durable vs volatile state separation.
   - Provide built-in runnable `clock-skew-bug` and `simulated-partition-split` scenarios that print a replayable `SEED=<u64>` line on failure and export failing traces directly into `ratchet formal trace`.
3. **Register `deterministic simulation` in the Tier 2 verification catalogue and templates.**
   - Extend trigger syntax in `scripts/application_types.py`, `scripts/triggers.py`, and `scripts/conformance.py` to support disjunctive clauses (`or`) with parenthesized conjunctions (`(a and b)`).
   - Add `deterministic simulation` (`Tier 2`, trigger `code:scheduled-work or (code:concurrency and code:outbound-call)`, `collection = true`, proofs `["clock-skew-bug", "simulated-partition-split"]`) across `skills/method/application-types.toml`, `skills/method/tiers.md`, `skills/adopt/templates/docs/process/binding.md`, `skills/adopt/templates/justfile`, and `scripts/pages_lane.py`.
4. **Surface governance telemetry, audit checks, and built-in bite proofs.**
   - Extend `ratchet stats` (`crates/ratchet-core/src/telemetry.rs` and `scripts/fleet.py`) with `formal_run` ingestion (including repo-local `.ratchet/formal-cache.json`) and four coverage metrics: `formal_models_total`, `formal_models_passing`, `formal_states_explored`, and `formal_cached_runs`.
   - Extend `scripts/audit.py --area formal` to inspect `formal/manifest.toml`, cached formal run status, and model-bite specs alongside `formal_model.py` staleness.
   - Register `formal` and `dst` in `scripts/ratchet_run.py` and add three built-in bite proofs in `scripts/bite.py` (`formal` planted invariant violation, `dst: clock-skew-bug`, and `dst: simulated-partition-split`).

## Considered options

- **Require external JVM/SMT/theorem-prover binaries for every `ratchet formal` invocation.** Rejected: forces heavy per-runner toolchain installs before a team can adopt even a simple state-machine model, defeating democratization and breaking air-gapped or lightweight CI environments. External provers remain first-class via `prover_cmd`, while the built-in BFS checker, proof guard, and DST engine run out of the box with zero dependencies.
- **Add separate `deterministic simulation` rows for `code:scheduled-work` and `code:concurrency and code:outbound-call` instead of extending trigger expressions.** Rejected: duplicates a single Tier 2 gate (`just dst`) across two rows and forces redundant bite declarations; supporting disjunctive DNF clauses keeps one clean catalogue row and generalizes cleanly for future triggers.
- **Emit only raw JSON counterexamples without visual or test-stub rendering.** Rejected: raw JSON traces slow down human diagnosis and require manual transcription into regression tests; generating both a Mermaid `stateDiagram-v2` chart and a runnable failing test stub closes the loop directly.

## Refutation criterion

This decision is wrong if:

- `ratchet formal check` or `scripts/formal.py check` fails to return `cached: true` on an unchanged model or returns a stale cached pass after a spec or mirrored file changes,
- a planted invariant violation, proof escape (`sorry`/`admit`/undeclared `axiom`), `clock-skew-bug`, or `simulated-partition-split` passes unchecked,
- replaying a failing DST run with its reported `--seed <u64>` fails to reproduce the exact failing trace deterministically,
- `scripts/formal_model.py` breaks backward compatibility for any existing caller or test,
- any shipped file under `skills/`, `scripts/`, `hooks/`, or `workflows/` leaks a banned stack-tool name caught by `just leaks` or `hooks/tests/test_stack_names.py`, or
- Rust workspace line coverage falls below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement or branch coverage falls below 100%.

## Consequences

- Any adopted repository can initialize, verify, cache, and bite-prove formal models and deterministic simulations with zero external dependencies, while plugging in external provers via `prover_cmd` when needed.
- Repositories that introduce `code:scheduled-work` or combine `code:concurrency` with `code:outbound-call` automatically owe `deterministic simulation` in Tier 2 backed by `clock-skew-bug` and `simulated-partition-split` proofs.
- `ratchet stats` and `audit.py --area formal` give operators continuous visibility into formal model pass rates, explored state counts, and cache health.
