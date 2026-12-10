# 0125: Diagnostic-matched bites and two-tier test tamper guards

## Status

Accepted.

## Context

Ratchet verifies that gates catch real defects via `quality/bites.toml` (`scripts/project_bite.py`) and protects gate definitions via PreToolUse path guards (`guards/manifest.toml`) and the merge judge (`scripts/merge_ready.py`). Three tamper-resistance gaps remained in this verification core:

1. **False bites on accidental crashes:** A bite fault could cause a gate to fail with an accidental runtime, syntax, import, missing-file, or permission crash while still exiting non-zero. Without explicit crash rejection (`DEFAULT_FORBIDDEN_CRASHES` and `forbid`) and multi-pattern / regex diagnostic matching (`expect`), a broken fault could look green or miss nuanced diagnostic assertions.
2. **Contract, regression, acceptance, and ground-truth tests had no edit-time additive guard:** Agents could silently rewrite or delete pre-existing contract tests or immutable ground-truth fixtures on a feature branch because only `records` (`GLOSSARY.md` and `docs/adr/**`) used `edit = "append"`, and `records` only enforced additivity at edit time on the default branch.
3. **Ordinary test assertion weakening was invisible to the merge judge:** Unit test files outside `## Recorded outputs` could have pre-existing assertions weakened or deleted to make broken code pass without routing the pull request to owner review, yet locking all test files at PreToolUse time would block legitimate unit-test refactoring.

We considered locking all test paths (`tests/**`) with PreToolUse `edit = "deny"` or failing CI red on any modified test assertion. Both alternatives were rejected: locking all unit tests halts routine test refactoring, and failing CI red on ordinary assertion updates creates friction when intentional behavior changes require updating unit tests.

## Decision

1. **Diagnostic-matched bites with crash rejection (`scripts/project_bite.py`, `scripts/conformance.py`, `scripts/upgrade.py`):**
   - Extend `[[bite]]` in `quality/bites.toml` with:
     - `expect`: a non-empty string or non-empty list of substring/regex patterns that must appear more frequently in the planted failure output than in the clean green run.
     - `forbid`: optional list of substring/regex patterns that must not appear in the failing output.
     - `allow_crash`: optional boolean (default `false`); when `false`, matching any universal crash signature in `DEFAULT_FORBIDDEN_CRASHES` (`SyntaxError`, `IndentationError`, `ImportError`, `ModuleNotFoundError`, `command not found`, `No such file or directory`, `Permission denied`) fails the bite as `FALSE BITE` rather than counting as biting.
   - `conformance` checks every `[[bite]]` for a non-empty `expect` diagnostic pattern under rule `bites`. New adoptions and newly added bites without `expect` fail red, while existing adopted repositories upgrading via `scripts/upgrade.py --apply` record legacy entries missing `expect` in `quality/owed.toml` so upgrades stay green while `/ratchet:fill` backfills them.

2. **Two-tier test tamper defense — Tier A: additive-only `test-contracts` PreToolUse guard (`hooks/ratchet_guards/`, `skills/adopt/templates/guards/manifest.toml`):**
   - Add an `edit = "append"` guard group `test-contracts` covering `tests/contracts/**`, `tests/regressions/**`, `tests/acceptance/**`, and `tests/ground-truth/**`.
   - Enforce `test-contracts` additivity in PreToolUse on **every branch** (not only the default branch), and deny shell writes/deletes and destructive patches on every branch:
     - Creating a brand-new file in any of the four directories is allowed.
     - Appending new test cases/lines to an existing file under `tests/contracts/`, `tests/regressions/`, or `tests/acceptance/` is allowed when every non-blank line from the merge base remains intact in the same relative order.
     - Modifying or deleting any existing non-blank line or file in `tests/contracts/`, `tests/regressions/`, or `tests/acceptance/` is denied (`not additive: modifies or removes existing contract test lines` or `not additive: it is deleted`).
     - Any modification or deletion of an existing committed file under `tests/ground-truth/` is denied (`not additive: ground-truth fixtures are immutable once committed`).
   - `guard-diff` and `merge_ready.py` reuse the same `records.note` check as a second line of defense for edits made outside PreToolUse.

3. **Two-tier test tamper defense — Tier B: changed-assertion tamper detector (`scripts/test_tamper.py`, `scripts/merge_ready.py`, `scripts/ratchet_run.py`):**
   - Add `scripts/test_tamper.py` (registered in `scripts/ratchet_run.py` as `test-tamper`), which reads `## Test paths` from `docs/process/binding.md` at `base` (so a branch cannot exempt its own tests) and inspects `git diff --unified=0` on pre-existing test files plus whole deleted test files.
   - Deleted `-` lines in pre-existing test files that are not blank, comment, or import lines and match stack-agnostic assertion/expectation patterns (plus whole deleted test files) are reported with exact file, line, and hunk text.
   - `test_tamper.py` exits 0 by default (and exits 1 only with `--fail`) so routine unit-test refactors never break CI red, while `scripts/merge_ready.py` calls `test_tamper.detect(...)` and routes any pull request with tampered pre-existing test assertions to `merge: owner` with reason `test-contract-change`.

## Consequences

- Accidental syntax, import, missing-file, or permission failures in bite proofs fail visibly as `FALSE BITE` instead of masquerading as valid gate proofs.
- High-trust contract, regression, acceptance, and ground-truth tests cannot be silently weakened or deleted by an agent mid-session on any branch.
- Ordinary unit tests remain refactorable without blocking CI, while any change that weakens or deletes pre-existing assertions is reliably escalated to the owner at merge time.
- Existing repositories without `test-contracts` in `guards/manifest.toml` continue passing `settings-check` and `conformance`, while new adoptions receive `test-contracts` from the template manifest.

## Refutation criterion

This decision is wrong and should be revisited if:

- `test_tamper.py`'s stack-agnostic assertion matcher produces high false-positive owner escalations on routine non-assertion refactors (for example, renaming helpers or formatting comments/imports), or misses common assertion weakening patterns in practice.
- Line-preserving subsequence additivity on `test-contracts` prevents legitimate test additions (for example, adding a case inside a closed wrapper block) so frequently that agents routinely open disputes to add new contract tests.
- `DEFAULT_FORBIDDEN_CRASHES` causes frequent false `FALSE BITE` rejections on valid bites that intentionally test syntax or missing-file errors without setting `allow_crash = true`.
