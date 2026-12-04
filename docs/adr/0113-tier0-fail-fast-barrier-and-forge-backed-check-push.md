# ADR 0113: Tier-0 fail-fast barrier in aggregate checks and forge-backed `check-push`

- Status: Accepted
- Date: 2026-12-04

## Context

`scripts/parallel.py` already implements `--first GATE...`, which runs the named fast gates first and stops before launching any remaining gate if a fast gate fails. However, the template `justfile` recipes `check`, `check-fast`, and `check-deep` did not pass `--first {{tier0_gates}}`. As a result, a Tier 0 failure (formatting, lint, comment check, commit subject, or type error) still launched expensive Tier 1 and Tier 2 gates (`suite-report`, `mutation-changed`, `bite`, container tests) in parallel on the same machine, burning minutes of CPU before reporting the obvious Tier 0 red.

A forensic audit of a real refactor pull request on a compiled Rust + TypeScript consumer repository (`morpheus` PR #285) showed 15m 16s writing code versus 60m 59s verifying code (4.0x verification-to-coding ratio). Two structural causes lived in Ratchet itself:
1. Local `check` launched Tier 1 alongside Tier 0, wasting minutes whenever a Tier 0 gate failed and increasing build-directory lock contention between Tier 0 type/lint checks and Tier 1 test/build gates.
2. On forge-backed repositories with sharded CI (`- Shards: 8`, where CI completes full Tier 1 in ~6 minutes across 8 runners), there was no built-in convenience recipe between `just tier0` (too narrow: skips changed tests, build, and contract checks) and `just check` (too heavy for every iterative push on an unsharded local host).

## Decision

1. **Tier-0 fail-fast barrier on `check`, `check-fast`, and `check-deep`.**
   - The template `justfile` passes `--first {{tier0_gates}}` to `parallel.py` in `check`, `check-fast`, and `check-deep`.
   - `scripts/conformance.py` checks that `check`, `check-fast`, and `check-deep` pass `--first {{tier0_gates}}` when they run `parallel.py`, with an automatic upgrade `Edit` so `upgrade.py --apply` updates existing repositories cleanly while leaving hand-edited recipes for an agent.
   - When Tier 0 is red, `check` finishes the remaining Tier 0 gates so all fast failures are reported together, then exits non-zero without starting Tier 1 or Tier 2. When Tier 0 is green, Tier 1 (and Tier 2 for `check-deep`) run immediately on warm compiler caches.

2. **Forge-backed `check-push` convenience entry point.**
   - Add `push_gates := "tests-changed build contracts-check change-size guard-diff settings-check conformance triggers incidents"` and `check-push` to the template `justfile`, running `{{parallel}} --partial --first {{tier0_gates}} {{serial0}} -- {{tier0_gates}} {{push_gates}}`.
   - List `check-push` in the binding template's Convenience table (not the required conformance table, so existing repositories do not break conformance until they adopt it).
   - `check-push` is strictly for iterative pre-push checks on forge-backed repositories whose sharded CI enforces full Tier 1 before merge. It never replaces `check` in `ci.yml`, `merge.py`, or no-forge repositories.

## Consequences

- **Positive:** Tier 0 failures stop in seconds instead of running heavy Tier 1/2 suites; on compiled stacks, Tier 0 warms compiler caches before Tier 1 acquires build locks; forge-backed repos get a fast, standard pre-push entry point without weakening CI or merge gates.
- **Trade-off:** On an already-green full `check` on an under-loaded host, Tier 1 starts after the slowest Tier 0 gate finishes (typically 5 to 25 seconds), which is smaller than the lock-contention savings on compiled stacks and far smaller than one avoided Tier 1 misfire.
- **No gate weakening:** Every Tier 1 and Tier 2 gate still runs on every pull request in CI, on `just check`, and on `just merge` in no-forge repositories.
