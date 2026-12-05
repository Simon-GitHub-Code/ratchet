---
status: accepted
---
# Deep verification proofs, storage fault injection, and adversarial scale bounds

Amends ADR 0101, ADR 0102, and ADR 0107.

Audits of high-consequence Ratchet repositories revealed four verification blind spots that neither the existing Tier 1/2 gates nor the `life:deployed` / `life:depended-on` triggers catch:

1. **Stateless contract fuzzing passes `deep interface conformance`:** `deep interface conformance` (`api-deep`) asks whether the interface holds under every sequence of calls, yet carried no required `[[bite]]` proof, allowing repositories to satisfy it with single-request schema fuzzing that misses multi-step stateful invariant breaks.
2. **Storage connections and mid-flight request cancellation are unguarded:** `survives failing dependencies` triggers only on `code:outbound-call` (external HTTP/gRPC calls), leaving database TCP drops, mid-commit resets, serialization/deadlock errors, and client-disconnect request cancellation untested even when `code:stored-format` is active.
3. **Database MVCC isolation anomalies and blocking DDL escape happy-path checks:** `idempotency and concurrent write safety` proved uncoordinated concurrent races without requiring barrier-stepped database isolation interleaving or lock-order checks, and `schema and ledger integrity` did not require catching lock-unsafe online migrations (`ACCESS EXCLUSIVE` table rewrites or non-concurrent index locks).
4. **Algorithmic complexity DoS and query-plan cliffs escape crash fuzzing and benign load tests:** `fuzzing` checks crashes rather than superlinear CPU or unbounded memory amplification on pathological valid inputs, and `perf`/`load` test benign workloads only after `life:depended-on`, missing unindexed full-table scans on realistic row volumes.

## Decision

1. **Add named proofs to three existing catalogue questions (`skills/method/application-types.toml`):**
   - `deep interface conformance`: add `proofs = ["stateful-sequence-break"]`.
   - `idempotency and concurrent write safety`: add `isolation-anomaly` alongside `duplicate-action` and `concurrent-race`.
   - `schema and ledger integrity`: add `blocking-migration` alongside `schema-integrity`.
2. **Add three Tier 2 catalogue questions that wait for life events under `standard` stakes and promote to code arrival under `high-consequence` stakes (matching `rolls back safely`):**
   - `survives storage faults and aborted requests` (`just storage-faults`, `applies-to = ["service", "app", "job"]`, `trigger = "life:deployed and code:stored-format"`, `high-consequence-trigger = "code:stored-format"`, `collection = true`, `proofs = ["transient-storage-fault", "aborted-request-leaks-lock"]`).
   - `resists adversarial resource exhaustion` (`just resource-bounds`, `applies-to = ["service", "job", "library"]`, `trigger = "life:depended-on and code:untrusted-input"`, `high-consequence-trigger = "code:untrusted-input"`, `collection = true`, `proofs = ["complexity-blowup"]`).
   - `query plan holds at scale` (`just query-plans`, `applies-to = ["service", "app", "job"]`, `trigger = "life:depended-on and code:stored-format"`, `high-consequence-trigger = "code:stored-format"`, `collection = true`, `proofs = ["query-plan-regression"]`).
3. **Ship a zero-dependency TCP fault-injecting proxy (`scripts/tcp_fault_proxy.py`):** a Python standard-library proxy supporting `pass`, `reset`, `drop`, `delay`, and `close_after_bytes` modes over a local HTTP control endpoint so any Ratchet repository can bind `survives storage faults and aborted requests` without installing an external proxy binary (while remaining free to bind an external fault proxy instead).
4. **Document multi-engine browser verification and metamorphic relations in `skills/method/tiers.md`:** recommend testing `web-ui` surfaces across at least two distinct browser engines (such as Chromium and Gecko/Firefox) under `accessibility` and `end to end`, and pairing differential oracles with metamorphic invariant checks under `differential oracle agreement`.
5. **Preserve smooth upgrades:** the new proofs and rows remain oweable through `quality/owed.toml` on upgrade (`upgrade.py --apply`) rather than joining `owed.NEVER`, so existing repositories upgrade cleanly and pay down the new proofs deliberately while new adoptions and safeguards bind them on arrival.

## Refutation criterion

This decision is wrong if:
- a `high-consequence` repository with `code:stored-format` or `code:untrusted-input` passes conformance without binding or owing the new proofs and Tier 2 rows,
- a `standard`-stakes repository before `life:deployed` and `life:depended-on` is forced to bind the three new Tier 2 rows instead of keeping them `later:`,
- `scripts/tcp_fault_proxy.py` requires any third-party dependency or fails to inject `reset`, `drop`, `delay`, and `close_after_bytes` faults reliably over loopback TCP, or
- an existing repository upgrading through `upgrade.py` breaks conformance without recording any newly owed findings cleanly.

## Considered options

- **Fold storage faults, adversarial complexity, and scale `EXPLAIN` checks into Tier 1 `idempotency`, `fuzz`, and `schema-integrity`:** rejected. Seeding realistic table volumes for `EXPLAIN`, running TCP fault proxies with client-abort storms, and measuring worst-case algorithmic bounds belong in Tier 2 rather than inflating the Tier 1 pull-request budget.
- **Require an external fault-proxy binary (such as Toxiproxy) in the method:** rejected. Ratchet keeps zero runtime dependencies; shipping a stdlib helper lets every stack adopt storage fault testing immediately while allowing stacks to choose a heavier external proxy when needed.
- **Make `multi-engine` a mandatory `[[bite]]` proof on `accessibility`:** rejected. `accessibility` applies to both `web-ui` and native `app` types, and native desktop/mobile apps do not run multiple web browser engines.
