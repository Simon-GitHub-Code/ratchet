---
status: accepted
---
# High-assurance verification catalogue: crash-consistent local persistence, supply-chain hygiene, wire compatibility, SSRF refusal, sanitized error envelopes, and UI quality gates

Amends ADR 0028, ADR 0103, and ADR 0127.

Five high-assurance verification families catch deterministic production, security, and client-experience failures cheaply without flaky wall-clock assertions, yet previously lacked dedicated catalogue questions, named bite proofs, or built-in stack-neutral plugin verifiers:

1. **Crash-consistent local persistence.** Local files, embedded stores, and write-ahead logs frequently pass functional tests while corrupting state on `ENOSPC`, torn writes, or truncated prefixes during crash recovery.
2. **Supply-chain install and integrity hygiene.** Advisory audits detect already-published CVEs, but do not stop unallowlisted package install scripts, missing lockfile integrity digests, or unreviewed new-package cooldown and transitive fan-out spikes at install time.
3. **Semantic and forward wire compatibility.** Snapshot diffs detect surface changes, but do not mechanically classify SemVer breaking changes (removed fields, incompatible type changes, or tightened required fields without a major bump) or verify that N-1 readers ignore additive unknown fields emitted by version N.
4. **Outbound SSRF refusal and sanitized error envelopes.** Static analysis and log redaction leave two high-impact runtime boundaries under-verified: outbound requests driven by untrusted input reaching RFC1918 private, loopback, link-local, or cloud-metadata (`169.254.169.254`) targets, and entry-point error responses leaking stack traces, internal file paths, secrets, or weak cryptographic details.
5. **Client bundle budgets and rendered UI fault hygiene.** Accessibility gates check rendered contrast and motion preferences in Tier 2, leaving Tier 1 without deterministic byte ceilings on built client bundles or checks for console, page, hydration, 4xx/5xx network errors, keyboard-only focus traps, and Unicode/DST boundary faults.

## Decision

1. **Register seven high-assurance questions and eight named bite proofs in `skills/method/application-types.toml`, `skills/method/code.md`, `skills/method/tiers.md`, and the adoption templates:**
   - `crash-consistent local persistence` (`just crash-persistence`, Tier 2, `trigger = "code:stored-format"`, `collection = true`, proof `torn-write-corrupts-state`).
   - `supply-chain install and integrity hygiene` (`just supply-chain`, Tier 1, `trigger = "code:dependency"`, proof `unallowlisted-install-script`).
   - `semantic and forward wire compatibility` (`just wire-compat`, Tier 1, `trigger = "code:public-interface"`, proofs `breaking-surface-without-major` and `unknown-field-breaks-prior-reader`).
   - `outbound SSRF refusal` (`just ssrf-refusal`, Tier 1, `applies-to = ["service", "app", "cli", "job"]`, `trigger = "code:outbound-call and code:untrusted-input"`, `collection = true`, proof `ssrf-private-ip-allowed`).
   - `error envelopes hide internals` (`just error-envelopes`, Tier 1, `applies-to = ["service", "web-ui", "app", "cli", "job"]`, `trigger = "code:entry-point"`, `collection = true`, proof `stack-trace-leaked-in-response`).
   - `client bundle within budget` (`just bundle-budget`, Tier 1, `applies-to = ["web-ui", "app"]`, `trigger = "code:user-interface"`, proof `bundle-budget-exceeded`).
   - `zero console, hydration, and keyboard-trap faults` (`just ui-faults`, Tier 1, `applies-to = ["web-ui", "app"]`, `trigger = "code:user-interface"`, `collection = true`, proof `console-error-or-focus-trap`).
2. **Ship a zero-dependency, stack-neutral verifier `scripts/high_assurance_checks.py` registered in `scripts/ratchet_run.py` (`high-assurance`) and proven in `scripts/bite.py`:**
   - `check-error-envelope`: fails red when serialized error payload samples leak stack traces, internal absolute paths, or secret/credential patterns.
   - `check-wire-compat`: compares base and head JSON schemas to catch breaking removals, type changes, or tightened required fields without a major SemVer bump, and verifies N-1 forward compatibility on additive unknown fields both via schema strictness checks and an optional `--reader-cmd` probe.
   - `check-ssrf-target`: parses outbound URLs and IP literals offline with stdlib `urllib.parse` and `ipaddress`, refusing non-http(s) schemes, `localhost`/`.local`/`.internal` hostnames, RFC1918 private ranges, loopback, link-local/cloud-metadata (`169.254.169.254`), IPv6 ULA (`fc00::/7`), IPv4-mapped IPv6 private targets, and numeric IP obfuscations.
   - `check-bundle-budget`: checks built artefact glob groups and optional total byte ceilings against TOML or CLI byte limits, failing closed when a glob matches zero files.
   - Five built-in scenarios in `scripts/bite.py` prove each check bites on a planted fault (leaked stack trace, breaking wire change without major bump, N-1 unknown field rejection, SSRF metadata IP `169.254.169.254`, and bundle over budget).
3. **Classify the new gates cleanly for the `pages` lane and preserve non-breaking upgrades.** Add the six Tier 1 runtime/build gates (`supply-chain`, `wire-compat`, `ssrf-refusal`, `error-envelopes`, `bundle-budget`, `ui-faults`) to `CODE_RUNTIME_TIER1_GATES` and `crash-persistence` to `TIER2_GATES` in `scripts/pages_lane.py`. Keep all seven questions under standard `binding` / `bites` conformance rules (not `owed.NEVER`) so `scripts/upgrade.py --apply` records them in `quality/owed.toml` on existing adopted repositories with zero red regressions, while adding eight bite mutations to `scripts/conformance.py` proving every new proof bites.

## Refutation criterion

This decision is wrong if:

- `scripts/high_assurance_checks.py` depends on third-party packages, makes live network/DNS calls during `check-ssrf-target`, or leaks stack-tool names into shipped plugin files,
- any of the five built-in `scripts/bite.py` scenarios or eight `scripts/conformance.py` proof mutations fails to bite on its planted fault,
- `semantic and forward wire compatibility` or `outbound SSRF refusal` introduces non-standard trigger grammar that breaks existing adopted bindings, or
- upgrading an older adopted repository via `scripts/upgrade.py --apply` fails red instead of recording the seven new questions cleanly in `quality/owed.toml`.

## Considered options

- **Add `or` trigger expressions to `scripts/application_types.py` for `semantic and forward wire compatibility` (`code:public-interface or code:stored-format`).** Rejected: Ratchet's trigger grammar deliberately supports only `always`, single `code:`/`life:` atoms, and `and` conjunctions across `application_types.py`, `triggers.py`, and `conformance.py`; using `code:public-interface` stays 100% compatible with existing bindings while `old data still loads` and `crash-consistent local persistence` already guard `code:stored-format`.
- **Fold error-envelope, SSRF, wire-compat, and bundle checks into existing gates (`log-redaction`, `sast`, `api-check`, `perf`).** Rejected: each family carries a distinct trigger, proof fault, and remediation boundary (`perf` is `off-ci` while bundle size is a deterministic Tier 1 byte check; `log-redaction` targets structured logs while `error-envelopes` checks client-facing responses; `api-check` snapshots surface changes while `wire-compat` enforces SemVer and N-1 forward compatibility).
- **Ship four separate single-purpose scripts instead of `scripts/high_assurance_checks.py`.** Rejected: one cohesive subcommand CLI keeps `scripts/`, `ratchet_run.py`, and `bite.py` compact while exposing independent subcommands for Signed Stack Pack recipes and bespoke bindings.
- **Put the new proofs in `owed.NEVER`.** Rejected: breaking existing adopted repositories on plugin upgrade violates Ratchet's non-breaking upgrade contract (ADR 0037); standard `quality/owed.toml` recording enforces the new gates immediately on fresh adoptions and incrementally on upgraded repositories.
