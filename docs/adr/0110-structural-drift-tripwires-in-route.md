---
status: accepted
---
# Structural-drift tripwires in route.py

Observing multi-week histories across adopted repositories showed that architectural decay compounds across green merges in three measurable, stack-neutral ways: repeated co-change coupling between product files, single-file churn hotspots (central protocol or hub files touched by a large fraction of feature PRs), and file-cap crowding (a high share of product files hugging the configured file-length ceiling).

## Decision

1. **Add `scripts/drift.py`, a stack-neutral structural-drift detector.** Over a rolling window of recent first-parent merges on the default branch (default `window = 15`, requiring at least 5 product-touching commits before firing), `scripts/drift.py` computes three signals using only git history, the binding's `## Test paths` / `## Architecture` globs, and line counts of tracked product files:
   - **Co-change hotspots:** pairs of product files modified together in at least `40%` of recent product-touching commits (minimum 4 co-changes), excluding bulk renames/refactors touching more than 30 product files.
   - **Single-file churn hotspots:** a product file modified in at least `35%` of recent product-touching commits (minimum 5 touches).
   - **File-cap crowding:** at least `20%` of tracked product files (minimum 5 files) sitting within `15%` of the declared or inferred per-file length ceiling (when the binding declares a numeric file-length limit in `## Limits`, else skipped).
2. **Surface as one non-blocking `also:` line in `scripts/route.py`.** When one or more signals fire, `route.py` prints a single advisory `also:` line summarizing the triggered signals and pointing to `/ratchet:architecture` (or a structural refactoring pass). It never blocks a merge or changes `next:`.
3. **Snoozeable until metrics worsen.** `route.py --decline drift` records the current metric snapshot in `.ratchet/events.tsv` under event `drift`. The `also:` line stays suppressed until a new signal appears or a recorded signal worsens beyond its declined value.
4. **Machine-readable output.** `python3 scripts/drift.py --root <dir> --json` emits the computed signals as JSON so external weekly digests or reports can consume the exact same calculations without duplicating logic.

## Refutation criterion

This decision is wrong if:
- `drift.py` fires noisy false positives on small repositories (< 5 product-touching commits) or counts config/workflow/test/doc files as product co-change hotspots,
- `route.py --decline drift` fails to silence unchanged signals or fails to re-trigger when metrics worsen, or
- computing drift adds noticeable latency (> 200ms) to `/ratchet:next` on normal repositories.

## Considered options

- **Make structural drift a blocking Tier 1 gate.** Rejected: coupling and hotspot metrics are heuristic design signals, not objective pass/fail invariants; blocking PRs on them encourages gaming rather than thoughtful refactoring.
- **Simple fixed-cadence reminder every N merges without metrics.** Rejected: reminders without concrete file pairs and churn counts become background noise and get ignored.
