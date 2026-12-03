---
status: accepted
---
# Vertical tracer-bullet slicing and function-centered module limits

Amends ADR 0045 and ADR 0104 guidance.

Auditing six Ratchet-adopted repositories exposed two places where method guidance pushed agents into poor code shape:

1. **Horizontal split examples.** `skills/method/SKILL.md` illustrated splitting oversized changes horizontally ("schema or migration changes before the stores and handlers that use them"), causing early slices to merge unexercised layers that cannot be run, curled, or visually demoed until several PRs later.
2. **Hard 400-line per-file cliffs.** Under "Limits are hard: split the unit", adoption routinely installed a 400-line per-file cap. In practice, 24–26% of product files in active repositories sat jammed at 350–400 lines while agents sheared off arbitrary 10–40 line spillover modules and shallow wrappers to stay under line 400.

## Decision

1. **Default to vertical tracer-bullet slices everywhere a change is split.** Update `skills/method/SKILL.md`, `skills/conjecture/SKILL.md`, and `skills/feature/SKILL.md` so oversized tickets and multi-ticket specs split into thin end-to-end vertical slices (walking skeleton / runnable slice with real contract -> persistence -> edge cases) rather than horizontal stack layers.
2. **Shift module limits from tight file-line cliffs to function complexity and cohesion.** Update `skills/method/code.md`, `skills/adopt/SKILL.md`, and `skills/adopt/templates/docs/process/binding.md` (`## Limits`) so:
   - hard Tier 0 limits focus on **function-level complexity, nesting depth, and function length**, paired with deep-module cohesion;
   - per-file length acts as a **generous runaway guard** (recommended soft warning around 600 lines, hard ceiling around 1,000 lines) rather than a 400-line cliff, preventing artificial spillover files and line golfing.
3. **Keep two-tier `change-size` ceilings unchanged.** Retain `product_lines = 1000` (autonomous), `product_lines_hard = 2500`, and `test_lines = 5000` (ADR 0104), relying on upstream vertical slicing rather than tighter diff-line caps.

## Refutation criterion

This decision is wrong if:
- raising guidance for per-file runaway caps leads to multi-thousand-line god files with high function complexity slipping past Tier 0, or
- vertical splitting rules fail to prevent horizontal "schema-only / store-only" slices in new multi-ticket features.

## Considered options

- **Tighten `change-size` back below 1,000 lines to force smaller slices.** Rejected: real repository data showed `high-consequence` and mutation-tested vertical slices legitimately require 500–2,400 product lines and up to 4,000+ test lines; tighter line caps triggered code and test golfing.
- **Remove file-length limits altogether.** Rejected: a generous runaway ceiling (~1,000 lines, warning ~600) still catches genuinely unsplit monoliths without penalizing cohesive domain modules.
