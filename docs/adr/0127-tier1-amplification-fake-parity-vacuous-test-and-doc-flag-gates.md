---
status: accepted
---
# Tier 1 deterministic verification wins: amplification bounds, test-double parity, zero skipped or vacuous tests, and CLI/config doc parity

Amends ADR 0028 and ADR 0103.

Four classes of production and verification failures are cheap to catch deterministically in Tier 1 without flaky wall-clock thresholds or heavyweight infrastructure, yet previously lacked dedicated catalogue questions, named bite proofs, or fail-closed plugin tooling:

1. **N+1 query and outbound-call amplification slips past unit and functional tests.** Functional tests on small fixtures pass even when a list or batch handler issues one storage query or outbound call per item, turning a small growth in data into a linear latency and load cliff in production.
2. **In-memory test doubles silently drift from real adapters.** Fast unit suites rely on fakes and stubs for outbound systems, but without running the same contract suite against both the double and the real adapter, error shapes, boundary checks, and edge semantics diverge while unit tests remain green.
3. **Silently skipped and assertion-free tests pass coverage and test-count checks.** A test suite can hit coverage targets or preserve test counts while skipping failing cases without an explicit off-CI marker or executing tests that assert nothing.
4. **Documented CLI flags, environment variables, and defaults drift from code.** Configuration refusal tests verify missing or invalid required settings at boot, but stale or misspelled flags, environment variables, and default values in user-facing documentation stay undetected.

## Decision

1. **Extend `scripts/junit_slice.py` with fail-closed skipped-test enforcement and a built-in bite.** Add `--no-skipped` (mutually exclusive with `--allow-skipped`), repeatable `--allow-skipped-prefix <prefix>` and `--allow-skipped-reason <substr>` allowlists for explicitly declared off-CI markers, and a whole-report `--check-skipped` mode (backed by `check_skipped(...)`) that fails red whenever any unexpected `<skipped>` testcase appears or when the report holds zero tests, printing every offending testcase label. Add a built-in bite scenario in `scripts/bite.py` proving `--check-skipped` bites on a planted `<skipped>` testcase while keeping all existing `junit_slice.py` flags backward compatible.
2. **Add four Tier 1 catalogue questions and named bite proofs in `skills/method/application-types.toml`:**
   - `bounded query and call amplification` (`just amplification-bounds`, `applies-to = ["service", "app", "job"]`, `trigger = "code:entry-point and code:stored-format"`, `collection = true`, proof `n-plus-one-query`): verifies per-request storage and outbound call counts stay bounded as item count grows.
   - `test doubles match real adapters` (`just double-parity`, all application types, `trigger = "code:outbound-call"`, `collection = true`, proof `fake-diverges-from-adapter`): verifies shared contract suites pass identically against both in-memory test doubles and real adapters.
   - `no skipped or assertion-free tests` (`just test-hygiene`, all application types, `trigger = "code:source"`, proof `vacuous-or-skipped-test`): verifies zero unexpected skipped tests (for example via `scripts/junit_slice.py --check-skipped`) and zero assertion-free tests.
   - `documented flags and env vars match code` (`just config-doc-parity`, `applies-to = ["service", "app", "cli", "job"]`, `trigger = "code:config-read"`, proof `undocumented-or-stale-config-flag`): verifies documented CLI flags, environment variables, and defaults match what the code reads.
3. **Keep `config-doc-parity` active on the `pages` lane while skipping code/runtime gates.** Add `test-hygiene`, `amplification-bounds`, and `double-parity` to `CODE_RUNTIME_TIER1_GATES` in `scripts/pages_lane.py`, and leave `config-doc-parity` out so documentation-only pull requests still verify CLI and configuration documentation against code.
4. **Prove every new proof in conformance self-tests and preserve smooth upgrades.** Add bite mutations for all four proofs in `scripts/conformance.py`. Keep the new rows and proofs under standard `binding` / `bites` conformance rules (not `owed.NEVER`) so `scripts/upgrade.py --apply` records them in `quality/owed.toml` on existing adopted repositories without turning upgrades red.

## Refutation criterion

This decision is wrong if:

- `scripts/junit_slice.py --check-skipped` cannot cleanly separate explicitly marked off-CI skips from silent skips across JUnit XML producers,
- `bounded query and call amplification` relies on wall-clock latency instead of deterministic call counters and flakes on shared CI runners,
- `test doubles match real adapters` requires live third-party network calls in Tier 1 rather than a local adapter or recorded live-protocol contract fixture,
- `documented flags and env vars match code` is skipped on documentation-only pull requests, or
- upgrading an older adopted repository via `scripts/upgrade.py --apply` fails red instead of recording the new rows in `quality/owed.toml`.

## Considered options

- **Fold skipped-test enforcement into `test-counts` instead of a dedicated question.** Rejected: `test-counts` compares collected counts against the merge base (`head >= base`) and cannot distinguish an executed test with assertions from a newly added skipped or assertion-free test.
- **Create a standalone `scripts/check_skipped.py` script instead of extending `scripts/junit_slice.py`.** Rejected: `scripts/junit_slice.py` already parses JUnit XML with stdlib `xml.parsers.expat` and is already wired into shared-report `suite` workflows; extending it avoids duplicate XML parsing and keeps one JUnit XML reader in the plugin.
- **Skip `config-doc-parity` on the `pages` lane with the other new Tier 1 gates.** Rejected: editing user-facing Markdown documentation is the primary way CLI flag and environment-variable docs drift from code, so documentation-only pull requests must still run `config-doc-parity` (like `doctests` and `doc-coverage`).
- **Put the four new proofs in `owed.NEVER`.** Rejected: breaking existing adopted repositories immediately on plugin upgrade violates Ratchet's non-breaking upgrade contract; recording them in `quality/owed.toml` enforces them immediately on new adoptions while allowing incremental adoption on existing repositories.
