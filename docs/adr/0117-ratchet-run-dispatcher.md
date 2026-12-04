# ADR 0117: Thin `ratchet_run.py` CLI dispatcher

- Status: Accepted
- Date: 2026-12-04

## Context

Every adopted consumer repository duplicates ~25 identical method-owned passthrough recipes in its `justfile` (`plugin-pin`, `ratchet-lowered`, `guard-diff`, `settings-check`, `settings`, `conformance`, `triggers`, `incidents`, `merge-ready`, `merge`, `hooks-installed`, `hooks-install`, `snapshots`, `snapshots-check`, `suppressions`, `suppressions-staged`, `flags`, `flags-expired`, `commits`, `markers`, `markers-staged`, `prose`, `change-size`, and more), inflating consumer `justfile`s to 545–1,084 lines and making routine upgrades noisier than necessary.

## Decision

Ship `scripts/ratchet_run.py`, a zero-dependency thin dispatcher that resolves and executes every built-in method subcommand (`--list`, `plugin-pin`, `conformance`, `merge-ready`, `guard-diff`, `staged-router`, `mutation-plan`, `with-pgroup`, `test-counts`, etc.) from one entry point (`RATCHET_PLUGIN/scripts/ratchet_run.py <command> [args...]`).

## Consequences

- **Positive:** Consumer `justfile`s and interactive terminal/agent sessions can invoke any built-in Ratchet script through one uniform dispatcher instead of repeating script paths and default flags across every repository.
- **Compatibility:** Existing direct script invocations and `justfile` recipes remain 100% intact; adoption of `ratchet_run.py` is incremental and non-breaking.
