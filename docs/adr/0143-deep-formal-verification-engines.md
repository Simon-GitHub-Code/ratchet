---
status: accepted
---
# Deep formal verification engines: trace-check, policy proofs, lockstep refinement, and conservation invariants

Amends ADR 0142.

## Context

ADR 0142 introduced executable model checking (`ratchet formal check`), counterexample rendering (`ratchet formal trace`), and Deterministic Simulation Testing (`ratchet formal dst`). While those engines verify standalone models and simulated fault schedules, four high-leverage verification gaps remained between formal specifications and production code:

1. **Spec-vs-runtime drift:** real execution traces and telemetry span logs emitted by integration tests or DST runs could silently diverge from the state-machine specification's `Init`, action guards, updates, or invariants without failing a deterministic gate.
2. **Access-control policy gaps and refactor drift:** authorization policies tested only by hand-picked examples miss edge-case role, tenant, and action combinations; teams also lacked a zero-dependency proof of behavioral equivalence (`∀ x. old(x) <=> new(x)`) during policy refactors.
3. **Implementation refinement drift:** state-machine specs could remain green while production implementations violated transitions on specific action sequences, and unshrunk 20–30 step counterexamples slowed debugging.
4. **Financial and exact-quantity conservation leaks:** ledger and billing code suffered from floating-point drift, rounding loss (`1000/3 -> 333`), double-entry imbalances, skipped or replayed nonces, and unauthorized supply changes.

## Decision

1. **Ship four zero-dependency deep formal verification engines in both Rust (`crates/ratchet-core/src/formal_deep.rs` + `crates/ratchet-cli/src/formal_deep_cli.rs`) and stack-neutral stdlib Python (`scripts/formal_deep.py`, wired under `scripts/formal.py` and `scripts/ratchet_run.py`):**
   - **Runtime Trace-to-Model Conformance (`ratchet formal trace-check`):** validates JSONL/JSON runtime traces (including telemetry-style `name` + `attributes` records and stringified DST traces) against a state-machine specification (TOML or TLA-style text), verifying Step 0 `Init`, action existence, guard satisfaction, transition updates, and invariants. Fails closed on the first diverging step with expected vs observed state and a Mermaid `stateDiagram-v2` chart highlighting `[DRIFT: ...]` or `[VIOLATES ...]`.
   - **SMT / Access-Control Policy Proofs (`ratchet formal policy`):** parses declarative TOML policy specs (`default`, `[domains]`, `[[rule]]`, `[[property]]`) with implication (`=>`) and biconditional (`<=>`) predicates, exhaustively verifies every tuple in the finite domain Cartesian product with zero sampling blind spots, supports `--compare <old.toml>` refactor equivalence proofs, emits standard SMT-LIB2 proof obligations (`--smt-out <path.smt2>`), and supports optional external solver execution (`--solver-cmd`). Fails closed with the exact violating assignment tuple.
   - **Lockstep Model-Based Refinement (`ratchet formal refine`):** drives a formal reference model lockstep against an implementation oracle (`--impl-cmd` receiving JSON action batches or built-in deterministic drift driver) across seeded random action sequences (`SplitMix64` + `XorShift64*`). On any state divergence, runs delta-debugging subsequence shrinking to emit a minimal counterexample action sequence, `SEED=<u64>`, expected vs observed state, a Mermaid `stateDiagram-v2` chart, and a runnable failing regression test stub (`--out-test <path>`).
   - **Conservation & Exact-Arithmetic Invariants (`ratchet formal conservation`):** verifies ledger specs (TOML and/or JSONL streams) using exact integer minor units and exact rational arithmetic (`i128` + reduced `Rational` in Rust; `int` + `fractions.Fraction` in Python — zero floats). Rejects floating-point values and fractional rounding drift (`conservation-leak`), non-monotonic nonces (`nonce_violation`), unbalanced debits/credits (`double_entry_imbalance`), unauthorized supply mutations (`unauthorized_supply_change`), and negative balances on non-negative accounts (`negative_balance`).
2. **Extend the verification catalogue, audit metrics, and built-in bite proofs:**
   - Add `policy-escalation-gap` proof to `authorization and tenant isolation` and `conservation-leak` proof to `exact-value and unit safety` in `skills/method/application-types.toml`, `skills/method/tiers.md`, and `scripts/conformance.py`.
   - Surface recorded deep formal check results (`.ratchet/formal-deep-cache.json`) in `scripts/audit.py --area formal`.
   - Add four built-in bite proofs to `scripts/bite.py` proving `trace-check`, `policy`, `refine`, and `conservation` each go red on planted faults and green on clean baselines.

## Considered options

- **Delegate policy proofs exclusively to an external SMT solver binary.** Rejected: external binaries complicate air-gapped and lightweight CI adoption. Exhaustive finite-domain evaluation proves universal security properties with zero external dependencies while `--smt-out` and `--solver-cmd` remain first-class for external SMT-LIB2 solvers.
- **Represent ledger exact values with 64-bit IEEE-754 floats and an epsilon tolerance.** Rejected: epsilon comparisons mask real minor-unit conservation leaks (`1000/3` vs `333`) and violate exact-quantity discipline; `i128` plus exact rational arithmetic eliminates rounding blind spots completely.
- **Report raw unshrunk refinement action traces without delta-debugging.** Rejected: random 20+ step traces obscure the minimal failing interaction; shrinking to a minimal valid subsequence produces concise, immediately actionable counterexamples and regression tests.

## Refutation criterion

This decision is wrong if:

- `trace-check` accepts an illegal runtime transition, unsatisfied guard, wrong post-state, or violated invariant without emitting the diverging step and Mermaid `stateDiagram-v2` drift chart,
- `policy` misses a cross-tenant escalation tuple or refactor behavioral drift in any finite domain combination, or emits malformed SMT-LIB2 syntax,
- `refine` fails to catch a lockstep implementation divergence or fails to shrink a multi-step failing sequence reproducibly by `SEED=<u64>`,
- `conservation` accepts a floating-point amount, fractional rounding leak, unbalanced double-entry transfer, replayed/skipped nonce, unauthorized mint/burn, or negative balance,
- any shipped file under `skills/`, `scripts/`, `hooks/`, or `workflows/` leaks a banned stack-tool name caught by `just leaks` or `hooks/tests/test_stack_names.py`, or
- Rust workspace line coverage falls below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement or branch coverage falls below 100%.

## Consequences

- Teams gain end-to-end executable formal verification from runtime traces to access-control policies, lockstep implementation refinement, and exact-arithmetic financial ledgers with zero external runtime dependencies.
- Repositories with `code:access-control` or `code:exact-quantity` (under `high-consequence` stakes) require explicit `policy-escalation-gap` and `conservation-leak` bite proofs.
- Both native Rust CLI (`ratchet formal <trace-check|policy|refine|conservation>`) and stdlib Python (`scripts/formal.py` / `scripts/formal_deep.py`) share identical schemas, exit codes, and offline parity.
