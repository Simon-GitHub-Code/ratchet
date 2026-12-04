# ADR 0116: Test-count re-baselining on feature and flag retirements

- Status: Accepted
- Date: 2026-12-04

## Context

`test-counts` blocks any pull request whose collected test count falls below the merge base. While that stops silent test deletion during normal feature work, it creates a dead end whenever a team intentionally retires a feature flag, deletes a frozen prototype, or removes a deprecated subsystem (`kiuas` disputes 0006 and 0007). Without an explicit, auditable re-baseline path, teams must either keep dead tests or raise manual disputes on every retirement.

## Decision

1. **Stack-agnostic helper (`scripts/test_counts.py`).**
   - `test_counts.py --base <commit> --head <N> --base-count <M>` passes when `head >= base_count`.
   - When `head < base_count`, it allows a re-baseline if and only if the branch either removes a flag from `flags.toml` or adds a `Retires: <subject>` line to an ADR under `docs/adr/*.md` relative to the merge base. Otherwise it exits 1 with an actionable diagnostic.
2. **Mandatory owner merge routing (`scripts/merge_ready.py`).**
   - Any branch adding a `Retires: <subject>` ADR line, or removing a `default = true` flag from `flags.toml` alongside edits/deletions under `## Test paths` (removing a `default = false` flag is already a `door` reason), produces a `retirement` reason and routes the pull request to `merge: owner`.
   - Removing a `default = true` flag without touching test files remains `merge: agent`.

## Consequences

- **Positive:** Intentional feature and flag retirements have a clean, deterministic, auditable path through `test-counts` instead of ad-hoc disputes.
- **Safety:** Agents cannot silently delete tests on normal PRs; any retirement re-baseline is explicitly recorded in `flags.toml` or `docs/adr/` and routed to `merge: owner`.
