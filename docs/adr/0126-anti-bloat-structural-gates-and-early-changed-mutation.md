---
status: accepted
---
# Anti-bloat structural gates and early changed-code mutation

Amends ADR 0028, ADR 0108, ADR 0120, and ADR 0124.

Retiring hard raw function-length and file-length cliffs (ADR 0124) removed incentives for line golfing and spillover modules, but without explicit structural anti-bloat gates agents can still introduce five slow-rot patterns early in a repository's life:

1. **Late mutation testing allows weak tests to accumulate before `life:depended-on`.** Keeping `changed-code mutation` deferred until `life:depended-on` lets coverage-only tests pile up across dozens of early modules, making later mutation hardening expensive even though changed-code mutation only mutates edited lines or functions.
2. **Whole-repository duplication percentages hide localized copy-paste bloat.** A 3% or 5% whole-repo clone ceiling allows a single pull request to paste large duplicated product blocks as long as the global ratio stays below the cap.
3. **Cohesion and coupling limits need executable bite proofs to replace file-length cliffs.** Without a required bite proof for mixed-responsibility modules, a `limits` gate can enforce only function complexity while letting unrelated responsibilities accumulate inside one god module or high-fan-out hub.
4. **Dead-code gates often miss single-caller pass-through indirection.** Traditional unused-symbol checks ignore a cross-file wrapper that has one caller and merely forwards arguments without adding a boundary, invariant, or transformation.
5. **High-churn hotspots accumulate complexity silently inside per-function caps.** Touching an already complex, frequently edited file can keep adding branches below the global function ceiling while steadily degrading the repository's highest-risk module.

## Decision

1. **Activate `changed-code mutation` from `code:source` by default.** Move `changed-code mutation` in `skills/method/application-types.toml` from `trigger = "life:depended-on"` (previously promoted to `code:source` only under `high-consequence`) to `trigger = "code:source"` under every stakes profile. Keep `full mutation` on `trigger = "life:depended-on"` with `high-consequence-trigger = "code:source"` so Tier 2 full-repository mutation stays deferred until users depend on the software while fast diff-scoped mutation catches weak assertions from the first source module.
2. **Require diff-scoped zero-new-clones on `duplication` with proof `new-clone-introduced`.** In addition to the whole-repository product duplication ceiling (exempting `## Test paths`, ADR 0120), Tier 1 `duplication` fails any newly added or edited product block of 35 to 50 tokens or more that duplicates product code within the change or against the existing repository. Bind `proofs = ["new-clone-introduced"]` to `duplication` in `skills/method/application-types.toml`.
3. **Require module cohesion (`LCOM4`) and efferent coupling (`Ce` / fan-out) enforcement on `size and complexity limits` with proof `split-responsibility-module`.** Replace raw file-length cliffs with explicit Tier 0 caps on module cohesion (`LCOM4 <= 1` or a bounded connected-components ceiling), efferent coupling / fan-out (`Ce`), and parameter count alongside cognitive/cyclomatic complexity and nesting depth. Bind `proofs = ["split-responsibility-module"]` to `size and complexity limits` in `skills/method/application-types.toml`.
4. **Require single-caller cross-file pass-through wrapper detection on `dead code and dependency hygiene` with proof `pass-through-wrapper`.** Extend Tier 0 `deadcode` beyond unreachable symbols and unused dependencies to reject single-caller cross-file pass-through forwarding wrappers and dead indirection that add no boundary, invariant, or transformation (preserving declared architecture seams, composition-root wiring, and plain-function delegation from decorated or generated entry points). Bind `proofs = ["pass-through-wrapper"]` to `dead code and dependency hygiene` in `skills/method/application-types.toml`.
5. **Add a Tier 1 `hotspot complexity did not rise` gate (`just hotspot-complexity`, `trigger = "code:source"`, proof `hotspot-complexity-rose`).** Any change touching an existing high-churn, high-complexity hotspot product file (ranked by commit frequency times complexity at the merge base) must not strictly increase that file's peak or total cognitive complexity. Treat `hotspot-complexity` as a change-scoped code/runtime Tier 1 gate (using `changed.py` and skipped on `pages`-only pull requests).
6. **Keep upgrades non-breaking via the owed ledger.** The new row and four new named proofs remain under standard `binding` / `bites` conformance rules (not `owed.NEVER`), so `scripts/upgrade.py --apply` rewrites `later: life:depended-on` to `later: code:source` on `changed-code mutation` and records newly required proofs or rows on older adopted repositories in `quality/owed.toml` until bound.

## Refutation criterion

This decision is wrong if:

- running `changed-code mutation` from `code:source` pushes Tier 1 pull-request loops past their loop budget on small repositories despite line-range scoping,
- diff-scoped clone checks (35 to 50+ tokens) trigger false positives on test fixtures or fail to exempt `## Test paths`,
- `split-responsibility-module` or `pass-through-wrapper` forces artificial merges across declared architecture boundaries or rejects plain-function delegation required for decorated/generated entry points, or
- upgrading an older adopted repository via `scripts/upgrade.py --apply` fails red instead of rewriting moved triggers and recording newly introduced proofs/rows in `quality/owed.toml`.

## Considered options

- **Add a separate Tier 0 `module cohesion and coupling` gate beside `size and complexity limits`.** Rejected: `size and complexity limits` (`just limits`) already owns complexity, nesting depth, cohesion, coupling, and parameter count (ADR 0120, ADR 0124); adding a second overlapping Tier 0 gate would duplicate scanning and configuration across repositories.
- **Keep `changed-code mutation` gated on `life:depended-on` for `standard` stakes.** Rejected: `changed-code mutation` only mutates changed lines or functions, so its cost scales with diff size rather than repository size, and running it from `code:source` prevents low-assertion tests from accumulating before external users arrive.
- **Put the four new proofs in `owed.NEVER` (`floor_proofs`).** Rejected: blocking existing adopted repositories immediately on plugin upgrade violates Ratchet's non-breaking upgrade contract; recording them in `quality/owed.toml` lets existing repositories adopt them incrementally while enforcing them immediately on newly adopted repositories.
