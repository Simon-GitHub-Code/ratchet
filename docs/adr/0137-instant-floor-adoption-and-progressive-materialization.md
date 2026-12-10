---
status: accepted
---
# 5-minute Instant Floor adoption and progressive materialization

Amends ADR 0028, ADR 0132, and ADR 0134.

Traditional Ratchet adoption pre-populated dozens of `later: <trigger>` stub rows in `docs/process/binding.md` and `justfile` before the repository had any entry points, stored formats, outbound calls, or user interfaces, turning day-one onboarding into a 35–45 minute ceremony. With declarative `ratchet.toml` (ADR 0132) and verified Signed Stack Packs (ADR 0134) in place, day-one adoption can be fast, compact, and active-only while preserving full progressive rigor as new application surfaces arrive.

## Decision

1. **Offer a 5-minute Instant Floor as the default fast path via `ratchet adopt` (`crates/ratchet-core/src/adopt.rs`).**
   - `ratchet adopt [--repo <dir>] [--registry <dir>] [--pack <id>] [--apply] [--force] [--json]` auto-detects the stack from the verified Signed Stack Packs registry (`packs::detect_packs`), accepts an explicit `--pack <id>`, or falls back cleanly to a stack-neutral skeleton when unlisted.
   - Generate an active-only `ratchet.toml` strictly under 100 lines with zero `later:` stub rows: `[project]` (`schema_version = 1`, `lifecycle = "draft"`, `merge = "owner"`, `application_types = ["code:source"]`), Tier-0 gates (`format`, `lint`, `types`, `secrets`) plus the Day-1 `unit` test gate, sensible `[ceilings]`, and core `[[guard]]` entries (`guards/manifest.toml`, `ratchet.toml`, `tests/contracts/**`, `tests/ground-truth/**`).
   - Scaffold matching `guards/manifest.toml` and active-only `quality/bites.toml` on `--apply`; print a non-destructive dry-run plan without `--apply`; refuse to overwrite an existing `ratchet.toml` unless `--force` is passed.
2. **Materialize newly triggered safeguards incrementally via `ratchet safeguard`.**
   - `ratchet safeguard [--repo <dir>] [--registry <dir>] [--pack <id>] [--trigger <app-type>] [--apply] [--json]` scans repository files against progressive trigger globs (`code:entry-point`, `code:stored-format`, `code:outbound-call`, `code:user-interface`, and verified pack triggers) or accepts explicit `--trigger <app-type>` arguments.
   - Compute only the incremental delta of newly triggered application types, gates, and bite templates not already present in `ratchet.toml` and `quality/bites.toml`, merging only those additions on `--apply` while leaving all existing gates, ceilings, and guards untouched.
3. **Ship a zero-dependency, stack-neutral Python bridge (`scripts/instant_floor.py`) and preserve 100% legacy compatibility.**
   - Wire `adopt-floor` and `safeguard-materialize` into `scripts/ratchet_run.py`, delegating to the compiled `ratchet` CLI binary when available and falling back to an identical pure-stdlib offline implementation backed by `scripts/stack_packs.py`.
   - Keep zero stack-tool names in `scripts/`, `skills/`, `hooks/`, and `workflows/`, and keep the existing template-and-binding adoption flow in `skills/adopt/SKILL.md` and `skills/adopt/templates/` intact so previously adopted repositories remain 100% conformant.

## Refutation criterion

This decision is wrong if:

- `ratchet adopt` produces a `ratchet.toml` of 100 lines or more, includes any `later:` stub row, fails `ratchet audit`, or overwrites an existing `ratchet.toml` without `--force`,
- `ratchet safeguard --apply` rewrites or drops existing gates/ceilings, duplicates already-present gates or bites, or materializes untriggered safeguards alongside a newly arrived trigger,
- any shipped file under `skills/`, `scripts/`, `hooks/`, or `workflows/` introduces a stack-tool name caught by `just leaks` or `hooks/tests/test_stack_names.py`,
- existing legacy adoption conformance (`just conformance-self-test`) regresses, or
- Rust workspace line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement/branch coverage drops below 100%.

## Considered options

- **Keep pre-populating all `later:` rows in `ratchet.toml` at adoption.** Rejected: recreates hundreds of lines of dormant boilerplate on day one, obscuring active gates and slowing initial onboarding.
- **Hardcode per-language adoption templates inside `scripts/instant_floor.py`.** Rejected: violates ADR 0028 and ADR 0134's stack-neutral boundary and trips `just leaks` / `test_stack_names.py`.
- **Replace the legacy `skills/adopt/templates/` flow outright.** Rejected: breaks backward compatibility with existing adopted repositories still using `docs/process/binding.md` and `justfile`.
