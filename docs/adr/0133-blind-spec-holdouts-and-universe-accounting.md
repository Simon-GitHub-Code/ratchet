---
status: accepted
---
# Blind spec-first holdout tests, PreToolUse holdout write-lock, `/ratchet:holdout`, and universe file accounting

Amends ADR 0042, ADR 0049, ADR 0060, and ADR 0128.

When the same agent session writes both the implementation and its acceptance tests—or reads work-in-progress implementation code while authoring tests—tests routinely mirror implementation quirks instead of testing the specification, and agents can weaken or alter failing tests during implementation. Independently, repositories with declared coverage groups or architecture parts can silently accumulate "dark matter" product source files placed outside every declared group and exclusion, escaping coverage and architectural accountability.

## Decision

1. **Introduce the blind spec-first holdout lifecycle engine (`scripts/holdout.py`).**
   - Manage active holdout locks in a repo-local, deterministic JSON file `.ratchet/holdout-lock.json` (`version`, `slug`, `active`, `paths`, `digests`, `proved_red`, `red_output_excerpt`, `created_at`) readable directly by both Python and Rust guards with zero git subprocess overhead.
   - Provide `lock` (computes SHA-256 digests, runs `--prove-red-cmd` with optional `--expect` pattern and refuses to lock if tests already pass green, writes `.ratchet/holdout-lock.json`, and records holdout digests into `docs/features/<slug>/verdict.json` when present or passed via `--verdict`), `verify` (checks every locked holdout path against its SHA-256 digest to catch out-of-band tampering), `unlock` (deactivates the lock after merge or via a verified `--dispute` record), `status`, and `context` (builds the blind Spec-Test Author context bundle from ONLY the ticket/spec, `GLOSSARY.md`, `docs/adr/`, and declared public interface signatures, explicitly excluding implementation bodies and `.scratch/` drafts).
2. **Enforce a PreToolUse holdout write-lock (`[ratchet:holdout-lock]`) in both Python (`hooks/ratchet_guards/`) and Rust (`crates/ratchet-guards/`) with golden parity.**
   - Whenever `.ratchet/holdout-lock.json` exists with `"active": true`, any PreToolUse edit, write, multi-edit, patch, shell redirect, writer command, inline script, or deletion targeting any path in `paths` or `.ratchet/holdout-lock.json` itself is denied with rule id `[ratchet:holdout-lock]`, taking precedence over `test-contracts` append rules and pointing agents to `/ratchet:dispute` if the spec itself is wrong.
   - Keep Python and Rust enforcement 100% parity-locked and verified across all runtimes in `hooks/tests/test_golden_parity.py`.
3. **Wire the Blind Spec-Test Author step into `/ratchet:feature`, `/ratchet:drain`, `workflows/pipeline.{js,py}`, and interactive `/ratchet:holdout` (`skills/holdout/SKILL.md`).**
   - Dispatch an isolated `holdout` stage before `implement` with blind context only, prove red, lock holdouts via `scripts/holdout.py lock`, and run `holdout-verify` after `implement` (directly with zero LLM calls in `workflows/pipeline.py`), forcing `request_changes` if SHA-256 integrity fails.
   - Preserve 100% backward compatibility for existing callers and tests by activating the stage via `args.holdout` (always passed by `/ratchet:feature` and `/ratchet:drain`) while providing `/ratchet:holdout` for interactive sessions.
4. **Add universe file accounting (`scripts/universe.py`) and wire it into `scripts/ratchet_run.py` and `scripts/bite.py`.**
   - Scan 100% of tracked product source files (`git ls-files`) and verify every file belongs either to a declared verification/coverage group (`guards/manifest.toml` `[universe]`, `quality/thresholds.toml` coverage groups, `docs/process/binding.md` architecture parts, or `ratchet.toml` `[[architecture.part]]` / `[coverage]` / `[universe]`) or to an explicit owner-approved exclusion with a non-empty `reason` (rejecting broad wildcards or unreasoned exclusions).
   - Exit non-zero listing every unaccounted dark-matter file, and prove the gate bites in `scripts/bite.py`.
   - Allow `[universe]` and `[[universe.*]]` sections in `guards/manifest.toml` cleanly in both Python and Rust manifest parsers.

## Refutation criterion

This decision is wrong if:

- an agent can edit, append to, overwrite, redirect into, or delete either a locked holdout test or `.ratchet/holdout-lock.json` while `"active": true` in either Python or Rust guards,
- `scripts/holdout.py lock --prove-red-cmd ...` locks tests that already pass green on the base branch,
- out-of-band tampering of a locked holdout file passes `scripts/holdout.py verify` or escapes detection after `implement`,
- `scripts/universe.py` exits 0 when a tracked product source file sits outside all declared groups and owner-approved exclusions, or accepts an exclusion without a reason, or
- Python branch coverage or Rust line coverage (on both `1.99.1` and `1.100.1`) drops below 100%, or external runtime dependencies are added.

## Considered options

- **Store the holdout lock inside `<git-common-dir>` instead of `.ratchet/holdout-lock.json`.** Rejected: a linked worktree shares `<git-common-dir>` across parallel `/ratchet:drain` worktrees, so one ticket's holdout lock would bleed into sibling worktrees; repo-local `.ratchet/holdout-lock.json` isolates each worktree and lets both Python and Rust guards read it deterministically with zero git subprocesses.
- **Rely solely on `test-contracts` (`edit = "append"`) in `guards/manifest.toml`.** Rejected: `test-contracts` permits appending new test cases and only locks existing lines, whereas active blind holdouts must be completely write-locked (including appends and lockfile edits) during implementation and work even in repositories without a `test-contracts` manifest entry.
- **Run universe accounting only on coverage reports (`scripts/coverage_groups.py`).** Rejected: coverage reports only list files the test runner imported or compiled; unimported "dark matter" product files never appear in a coverage report and are only caught by accounting against 100% of `git ls-files`.
