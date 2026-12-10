---
status: accepted
---
# Complexity-weighted soft change escalation and no raw line cliffs

Amends ADR 0104, ADR 0108, and ADR 0120.

Even after raising raw line ceilings in ADR 0120, hard raw line-count cliffs on functions, files, and pull-request diffs continued to produce three failure modes:

1. **Raw function-length and file-length cliffs still reward line golfing and spillover modules.** Formatted declarative code, exhaustive pattern tables, and cohesive domain modules routinely cross raw line limits despite low cognitive complexity and clear cohesion.
2. **Hard red `change-size` diffs punish large net-negative refactors and mechanical cleanups.** Deleting dead code, collapsing redundant layers, or renaming a symbol across 90+ files reduces complexity and net lines, yet a hard file-count or line-count cliff blocks CI red.
3. **Pre-deployment greenfield builds pay unnecessary owner-merge friction.** Before `- Life events:` declares `deployed`, rapid initial construction spans multiple modules and architectural parts without yet carrying production-user blast radius.

## Decision

1. **Retire hard raw function-length and file-length cliffs in Tier 0.** Update `skills/method/code.md`, `skills/method/tiers.md`, and `skills/adopt/templates/docs/process/binding.md` (`## Limits`) so hard Tier 0 structural limits enforce **cognitive/cyclomatic complexity, nesting depth, cohesion, coupling, and parameter count** — with no hard raw function-line or file-line cliffs. Tests remain exempt from clone/duplication checks (`duplication`).
2. **Make `change-size` a soft escalation metric (`merge: owner`), never a red CI cliff.** `scripts/change_size.py` never exits non-zero solely because lines, files, decision points, or touched architectural parts exceed a ceiling. It exits non-zero only on malformed configuration (such as invalid `[ceilings.change]` values, `hard < autonomous`, or invalid `- Generated:` globs). When a deployed repository exceeds a recorded ceiling, `change-size` prints a clear escalation warning and exits 0, while `scripts/merge_ready.py` routes the pull request to `merge: owner` with reason `size`.
3. **Measure complexity-weighted growth and architectural breadth as the primary ceilings.** `scripts/change_size.py` measures:
   - `decision_points_added` and `decision_points_delta` via a deterministic, stack-agnostic lexical decision-point counter over unified diff `+` and `-` hunks of changed product files (and untracked product files), skipping obvious single-line string literals and comments, and
   - `parts_touched`: the count of distinct declared `## Architecture` part paths touched by changed product files (read from the merge base).

   The template `[ceilings.change]` in `skills/adopt/templates/quality/thresholds.toml` defaults to:
   - `decision_points = 100`
   - `architecture_parts = 4`

   Legacy keys (`product_files`, `product_lines`, `test_lines`, `product_files_hard`, `product_lines_hard`, `files`, `lines`) remain parsed and honoured as soft escalation keys (and validated by `malformed()` and `ratchet-lowered`) so existing adopted repositories never break on upgrade.
4. **Exempt net-negative refactors and pre-`life:deployed` greenfield builds automatically.** Neither `change-size` warnings nor `merge_ready.py` `size` escalation fire when:
   - **Net-negative refactor:** `net_product_lines <= 0` and `decision_points_delta <= 0` (the change removes at least as many product lines and decision points as it adds, regardless of how many files or parts it touches), or
   - **Pre-`life:deployed` greenfield build:** the merge base and default-branch tip bindings do not declare `deployed` under `- Life events:` (unless `--enforce-pre-deployed` is passed to `change_size.py`).
5. **Stop aborting feature preflight on raw line or file estimates.** `scripts/feature_preflight.py` no longer refuses tickets solely because `## Size` estimates raw `Product lines` or `Product files` above a ceiling.

## Refutation criterion

This decision is wrong if:

- retiring hard raw line/file cliffs allows tangled, high-complexity functions or low-cohesion monoliths to slip past Tier 0 complexity, nesting, coupling, parameter, and dependency-direction gates,
- an agent auto-merges (`merge: agent`) a deployed, net-positive change exceeding `decision_points` or `architecture_parts` without owner review, or
- a net-negative refactor (`net_product_lines <= 0` and `decision_points_delta <= 0`) or a pre-`life:deployed` build is still escalated or blocked by `change-size`.

## Considered options

- **Keep hard `product_lines_hard = 5000` and `product_files_hard = 80` red cliffs alongside decision points.** Rejected: hard file/line cliffs still block large mechanical/net-negative refactors and reward line golfing whenever a slice lands near the boundary, while `merge: owner` already guarantees human review on deployed changes that add high complexity or span many architectural parts.
- **Count decision points via per-language AST parsers.** Rejected: the plugin has zero runtime dependencies and is strictly stack-agnostic; a deterministic stdlib lexical counter over unified diff hunks works across every stack with zero external tooling.
- **Remove `change-size` and `merge_ready.py` size escalation altogether.** Rejected: complexity-weighted and architectural-breadth escalation gives the owner an automatic review checkpoint when a deployed change introduces substantial new branching logic or cuts across many architectural boundaries.
