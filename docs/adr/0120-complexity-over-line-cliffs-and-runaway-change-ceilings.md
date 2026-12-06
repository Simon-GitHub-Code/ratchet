---
status: accepted
---
# Complexity-first limits and runaway change ceilings

Amends ADR 0104 and ADR 0108.

Production runs across multi-layer repositories exposed two remaining places where raw line-count cliffs still pushed agents into line golfing and disjoint files:

1. **Tight `change-size` cliffs on coherent vertical slices.** Multi-layer vertical slices in verbose formatted stacks (Rust, SQL migrations, OpenAPI contracts, TypeScript UI) routinely add 1,500–2,500 hand-written product lines across 25–40 files. Holding `product_lines = 1000` as the autonomous-merge ceiling produced noisy warnings and forced manual owner merges on nearly every coherent vertical PR even when every deterministic gate passed. Holding `product_lines_hard = 2500` created a late red cliff after 35–40 files were already written, causing agents at 2,508 lines to inline extracted helpers and shave lines to squeeze under 2,500 instead of slicing cleanly.
2. **Tight function-length and file-length caps on formatted code and tests.** Applying a 60-line function limit (`too_many_lines`) across `--all-targets` and a 1,000-line per-file limit to test suites forced agents to shear readable integration tests into disjoint modules and chop cohesive handlers into single-caller pass-through helpers, even when cognitive complexity (`<= 15`) was already low.

## Decision

1. **Raise default `[ceilings.change]` ceilings in `skills/adopt/templates/quality/thresholds.toml` to vertical-slice autonomous ceilings and true-runaway hard caps:**
   - `product_files = 40`, `product_files_hard = 80`
   - `product_lines = 2500`, `product_lines_hard = 5000`
   - `test_lines = 10000`
   Coherent vertical slices up to 2,500 added product lines and 40 files pass `change-size` without noisy warnings and merge autonomously when all deterministic gates and merge-judge rules pass (changes touching absolute paths, guard paths, one-way doors, or new dependencies still route to `merge: owner`). Changes between 2,500 and 5,000 product lines pass `change-size` and escalate to `merge: owner`; only changes above 5,000 product lines (or 80 product files / 10,000 test lines) fail red as runaways.
2. **Keep complexity strict and make raw function/file line counts runaway-only, exempting tests.** Update `skills/method/code.md`, `skills/method/tiers.md`, and `skills/adopt/templates/docs/process/binding.md` (`## Limits`) so:
   - hard Tier 0 limits center on **cognitive/cyclomatic complexity and nesting depth** (which cannot be gamed by line golfing), paired with dependency-direction boundaries and deep-module cohesion;
   - product **function length** acts as a generous runaway guard (~100–120 lines for formatted typed languages rather than a tight 60-line cliff) and **test functions are exempt** from function-length caps;
   - **test files are exempt** from per-file line caps (or hold a generous runaway guard), and product per-file length acts as a generous runaway guard (~1,200–1,500 lines) rather than shearing cohesive modules into shallow spillover files.
3. **Slice oversized multi-layer specs before writing code.** Update `skills/conjecture/SKILL.md` so tickets touching many architectural layers estimate size honestly before implementation and split into thin runnable vertical tracer-bullet tickets up front whenever a slice will approach `product_lines` / `product_lines_hard`.

## Refutation criterion

This decision is wrong if:

- raising the default change-size autonomous ceiling to 2,500 lines / 40 files lets unreviewable or defect-prone changes auto-merge past coverage, mutation, architecture, and complexity gates, or
- relaxing product function/file line caps and exempting tests lets tangled, high-complexity functions or low-cohesion monoliths slip past cognitive-complexity and dependency-direction gates.

## Considered options

- **Keep `product_lines = 1000` and raise only `product_lines_hard = 5000`.** Rejected: in multi-layer typed stacks, almost every coherent vertical feature exceeds 1,000 formatted product lines, turning the autonomous warning into constant noise and forcing owner manual merges on clean green PRs.
- **Remove `[ceilings.change]` completely.** Rejected: a generous runaway cap (5,000 product lines / 80 files / 10,000 test lines) still stops runaway megadumps while never pressuring normal vertical slices into line golfing.
