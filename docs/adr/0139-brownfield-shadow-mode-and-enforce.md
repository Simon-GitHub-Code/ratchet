---
status: accepted
---
# Brownfield shadow mode, local CLI reporting, and clean enforcement flip

Amends ADR 0132 and ADR 0137.

## Context

Existing brownfield repositories rarely begin at 100% coverage, zero inline suppressions, zero legacy prose comments, and zero flaky checks. Demanding a big-bang rewrite of legacy files before adopting the Ratchet method blocks adoption on mature codebases, while posting automated comments to remote pull requests during evaluation creates noisy forge spam and violates local-first privacy. Brownfield teams need a non-destructive, strictly local shadow mode that records their current codebase as the Day-1 ratchet floor, measures what Ratchet would catch over local commits and working trees, and flips cleanly to enforcement in a single branch/PR transition without touching legacy source code.

## Decision

1. **Provide non-destructive brownfield auto-baselining via `ratchet adopt --shadow` (`crates/ratchet-core/src/shadow.rs`).**
   - Scan the repository read-only without modifying any legacy source file and record five baseline metrics: `coverage_pct` (from `--coverage`, `coverage.xml`, `lcov.info`, `coverage.json`, or `0.0`), `max_cyclomatic` (from `--max-cyclomatic` or static token-based cyclomatic ceiling with headroom so legacy functions pass on Day 1), `suppressions` (existing inline suppression markers), `legacy_prose_comments` (existing standalone comment lines), and `test_count` (detected test cases or `--test-count`).
   - Materialize declarative `ratchet.toml` (extending the 5-minute Instant Floor with `[opt_ins] shadow_mode = true` and `[ceilings.thresholds]` baselines), `quality/thresholds.toml` (ratchet-compatible floors under `[coverage]`/`[tests]` and ceilings under `[ceilings.*]`), `.ratchet/shadow-baseline.toml`, and a local-only gitignored `.ratchet/shadow-log.jsonl`.
2. **Keep shadow evaluation and reporting strictly local via `ratchet shadow-report`.**
   - `record_shadow_eval`, `evaluate_shadow`, and `shadow_report` inspect local commits and working-tree checks (including single-retry flaky gate detection, guard-path hits, coverage drops, complexity spikes, and new suppressions), append JSONL records to `.ratchet/shadow-log.jsonl`, and combine `.ratchet/events.tsv` guard hits to report `would_auto_merge`, `would_catch` (with category breakdown), `guard_hits` (with top rule IDs), `ceiling_headroom`, and `baseline` in text or `--json`.
   - Zero remote PR writes or `gh pr comment` calls exist anywhere in shadow evaluation or reporting.
3. **Provide a single-transition enforcement flip via `ratchet enforce`.**
   - Verify the repository is currently in shadow mode, flip `opt_ins.shadow_mode` to `false` in `ratchet.toml` while preserving every recorded baseline floor in `ratchet.toml` and `quality/thresholds.toml`, update `.ratchet/shadow-baseline.toml` to `mode = "enforced"`, and emit a ready-to-review PR title and markdown body (`.ratchet/enforce-pr.md`) summarizing shadow-period evidence.
   - Support `--dry-run`, `--apply`, and optional `--branch <name>` strictly locally; invoke `gh pr create` only when `--open-pr` is explicitly passed.
4. **Ship a zero-dependency, stack-neutral Python bridge (`scripts/shadow_mode.py`).**
   - Register `shadow-adopt`, `shadow-report`, and `shadow-enforce` in `scripts/ratchet_run.py`, delegating to the compiled `ratchet` CLI when available and falling back to an identical pure-stdlib offline implementation with zero stack-tool names.

## Considered options

- **Require brownfield repositories to clean all legacy comments, suppressions, and coverage gaps before enabling Ratchet.** Rejected: creates an upfront rewrite barrier that prevents adoption on real legacy codebases.
- **Post shadow-mode findings as automated PR comments via the forge API.** Rejected: noisy, requires remote network tokens during local evaluation, and breaks offline workflows.
- **Store shadow baselines only in an untracked file outside `ratchet.toml` and `quality/thresholds.toml`.** Rejected: breaks continuity when flipping to enforced mode and disconnects the Day-1 floor from `scripts/lowered.py`.

## Refutation criterion

This decision is wrong if:

- `ratchet adopt --shadow --apply` modifies any legacy source file, fails `ratchet audit`, or fails to record detected coverage/complexity/suppressions/comments/test baselines,
- `ratchet shadow-report` performs any remote forge write or `gh pr comment` invocation, or fails to report `would_auto_merge`, `would_catch`, `guard_hits`, `ceiling_headroom`, and `baseline`,
- `ratchet enforce --apply` drops or loosens the recorded Day-1 baseline floor, modifies legacy source files, or opens a remote PR without explicit `--open-pr`,
- any shipped file under `scripts/`, `skills/`, `hooks/`, or `workflows/` introduces a stack-tool name caught by `just leaks` or `hooks/tests/test_stack_names.py`, or
- Rust line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement/branch coverage drops below 100%.

## Consequences

- Brownfield repositories can adopt Ratchet in seconds without touching legacy code, gather empirical local evidence over real commits, and transition to enforced ratcheting in one auditable PR anchored to their real baseline floor.
- All existing Python adoption scripts, templates, and conformance checks remain 100% backward compatible.
