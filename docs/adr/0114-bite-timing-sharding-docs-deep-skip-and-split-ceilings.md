# ADR 0114: Timing-weighted bite sharding, docs-only deep skip, and split local/CI ceilings

- Status: Accepted
- Date: 2026-12-04

## Context

Fleet audits across consumer repositories (`morpheus`, `engram`, `kiuas`, `video-studio`) surfaced three recurring verification-cost and ceiling-friction issues:
1. **`bite-all` shard imbalance:** `scripts/project_bite.py` weighted faults across shards using static heuristics and `quality/thresholds.toml` `[ceilings.seconds]`, ignoring the actual per-fault and per-gate durations already recorded in `.ratchet/timing.jsonl`. As a result, a single shard could take 2x to 3x longer than sibling shards.
2. **Docs-only `main` pushes burning full `deep` fleets:** ADR 0103 added the fail-closed `pages` lane for pull requests, but a docs-only or verdict-only push to `main` still launched every Tier 2 job (`mutation`, `bite-all`, `test-stability`, `fuzz`, `symbolic`, `sanitizers`) even when the previous `main` `deep` run was already green.
3. **Single ceiling shared across local machines and CI runners:** `[ceilings.loop] seconds` and `[ceilings.seconds]` applied one number to both a developer's multi-core workstation (unsharded local `check`) and 2-vCPU sharded CI runners, and had no allowance for occasional cold-cache builds even when `parallel.py` already recorded `cold-build` events.

## Decision

1. **Deterministic timing-weighted bite sharding (`project_bite.py --timing PATH`).**
   - `timing_weights(timing_path)` reads per-fault durations (`runrecord.facts(timing_path).faults`) and per-gate green medians from a shared `.ratchet/timing.jsonl` snapshot and converts them into integer LPT weights (`max(1, round(seconds / CEILING_WEIGHT_SECONDS))`).
   - Explicit `weight = N` entries in `quality/bites.toml` remain authoritative.
   - Timing-based weights are opt-in via `--timing PATH` so CI shards never drift on separate per-shard caches unless fed one shared snapshot, and `--shard-check N --timing PATH` verifies exact partition coverage.

2. **Fail-closed docs-only `deep` skip on `main` pushes (`pages_lane.classify_deep_push` + `ci_jobs.py --deep --previous-deep`).**
   - `ci_jobs.py --deep` accepts `--previous-deep green|red|none` (default `none`, fail-closed).
   - `pages_lane.classify_deep_push` activates only when `GITHUB_EVENT_NAME` is `push` (or unset locally; never `schedule` or `workflow_dispatch`), `RATCHET_FULL` and `RATCHET_BITING` are unset, `previous_deep == "green"` (so a docs push can never mask an already-red `main` `deep` run), and `HEAD~1..HEAD` touches only non-guard, non-sensitive pages under the ADR 0103 rules.
   - When active, `shape_tier2` skips all code/bite/stability/security/formal Tier 2 jobs (`DEEP_SKIP_GATES`) while keeping calendar-driven `flags-expired`.

3. **Split local vs CI ceilings and cold-cache margin (`loop_budget.py` + `budget.py`).**
   - `[ceilings.loop]` supports optional `local_seconds` (used for `Place.LOCAL`), `ci_seconds` (used for `Place.PR` and `Place.DEFAULT`), and `cold_margin` (multiplier `> 1.0` applied when `.ratchet/timing.jsonl` contains a `cold-build` record for the current `run` and `tree`), falling back to `seconds` when absent.
   - `quality/thresholds.toml` supports optional `[ceilings.ci_seconds]` (applied when `CI` is set) and `[ceilings.local_seconds]` (applied locally), overlaying `[ceilings.seconds]`.
   - Because `scripts/lowered.py` guards every key under `ceilings.*`, raising any split ceiling or `cold_margin` still requires a `Relaxes:` ADR.

## Consequences

- **Positive:** Shards pack evenly from measured fault durations; docs-only merges stop burning 15+ minutes of Tier 2 CI compute while never hiding a red `main`; local and CI ceilings stop fighting each other and tolerate rare cold builds without loosening steady-state ceilings.
- **Safety:** Every new optimization is fail-closed by default (`--previous-deep` defaults to `none`, `--timing` is explicit, `cold_margin` defaults to `1.0`, and `lowered.py` guards all new ceiling keys).
