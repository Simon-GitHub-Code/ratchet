---
status: accepted
---
# Anti-tautology test and oracle checks, immutable ground-truth fixtures, and black-box vs white-box mutation kill-rate split

Amends ADR 0050, ADR 0125, and ADR 0127.

Passing test suites, coverage targets, and aggregate mutation scores still leave three verification blind spots that agents can accidentally or mechanically satisfy without proving real behaviour:

1. **Tautological tests and duplicate oracles pass coverage and test-count checks.** Zero-assertion tests, self-comparisons (`assert f(x) == f(x)`, `assert True`), unconditional early-return or unticketed silent skips, mock-only checks with no observable state or output assertion, and differential oracles copy-pasted from the implementation under test all execute code and keep test counts green without refuting real bugs. Similarly, a broken oracle or property invariant that leaves the suite green proves the oracle is not actually exercising the invariant.
2. **Ground-truth fixtures must stay strictly immutable once committed.** Unlike additive contract suites under `tests/contracts/**`, `tests/regressions/**`, and `tests/acceptance/**` (where appending new cases is allowed on feature branches), committed reference fixtures under `tests/ground-truth/**` represent historical truth and must block all edits, appends, overwrites, and deletions in PreToolUse and merge checks alike — including when declared in a dedicated `ground-truth` manifest group.
3. **Aggregate mutation kill rates hide white-box overfitting.** A suite can achieve a high overall mutation kill rate solely through implementation-coupled unit tests while black-box and holdout suites (`tests/acceptance/**`, `tests/contracts/**`, `tests/spec/**`, `tests/ground-truth/**`) catch almost no mutants. Without splitting kill attribution between black-box/holdout and white-box-only kills, regressions in end-to-end or contract fault detection remain invisible.

## Decision

1. **Add `scripts/anti_tautology.py` (stdlib-only, zero stack-tool names) and register `anti-tautology` in `scripts/ratchet_run.py`.**
   - `check <paths...> [--root DIR] [--base REF] [--allow-skip-reason SUBSTR]... [--json]` analyzes Python test modules via `ast` and generic brace-delimited test files via a comment- and string-aware block parser, reporting all four tautology classes:
     - `zero-assertion`: test functions with zero assertion calls or error-guard assertions;
     - `self-comparison`: constant truthy assertions (`assert True`), structural AST self-comparisons (`assert f(x) == f(x)`, `assert x == x`, `assert 1 == 1`), tautological boolean disjunctions, and brace-delimited equivalents;
     - `early-return-skip`: unconditional `return` before any assertion, or unconditional skip markers/calls without a ticket/owner reference or allowlisted reason;
     - `mock-only`: tests that only invoke mock/patch verification helpers or inspect mock call attributes with zero observable state or output assertions.
   - `check` preserves `tests/ground-truth/**` fixture files without emitting false-positive zero-assertion findings and, when `--base <ref>` is supplied, flags any committed `tests/ground-truth/**` modification or deletion as `ground-truth-mutated`.
   - `oracle-independence --oracle <path> --impl <path> [--max-similarity 0.75] [--shingle-size 5] [--json]` computes normalized AST-shingle (for Python) or normalized lexical token-shingle Jaccard similarity between a differential oracle and the implementation under test, failing red above the configured threshold.
   - `verify-oracle --oracle <path> [--root DIR] [--json] --cmd <cmd...>` plants a deterministic fault into the oracle inside an isolated temporary workspace copy, verifies the clean run passes, and fails red if the test command still passes green with the broken oracle.
2. **Enforce strict `tests/ground-truth/**` immutability across PreToolUse and `anti_tautology.py`.**
   - Extend `hooks/ratchet_guards/manifest.py` so both `test-contracts` and dedicated `ground-truth` `edit = "append"` groups are `additive_locked` on feature branches.
   - Keep `hooks/ratchet_guards/records.py` rejecting any edit, append, overwrite, or deletion of committed `tests/ground-truth/**` files across `Edit`, `Write` (including `append = true`), `MultiEdit`, `apply_patch`, and `Bash` write/removal commands.
3. **Extend `scripts/mutation_survivors.py` with black-box vs white-box kill-rate attribution.**
   - Accept optional `killed_by` (string or list of test paths) on each JSONL mutant record while preserving 100% backward compatibility with existing JSONL inputs, CLI flags, and text output when `killed_by` and `--min-black-box-kill-rate` are absent.
   - Classify killed mutants into black-box/holdout kills (matching `--black-box-prefix`, defaulting to `tests/acceptance/`, `tests/contracts/`, `tests/spec/`, `tests/ground-truth/`) vs white-box-only kills, surfacing overall, black-box, and white-box-only kill rates in both text and `--json` output, and enforcing optional `--min-black-box-kill-rate`.
4. **Prove every new detector with built-in bites in `scripts/bite.py`.**
   - Add scenarios proving planted zero-assertion tests, self-comparisons, mock-only tests, copy-paste differential oracles, broken oracles not caught by tests, and white-box-only mutation kills below `--min-black-box-kill-rate` all bite deterministically.

## Refutation criterion

This decision is wrong if:

- `scripts/anti_tautology.py` produces persistent false positives on valid assertion patterns (such as error-guard tests or tests combining mock verification with observable state checks) or leaks stack-specific tool names into shipped plugin files,
- `oracle-independence` fails to distinguish a renamed copy-paste oracle from an independently structured reference implementation,
- `verify-oracle` mutates files in the real working tree instead of an isolated temporary copy,
- any PreToolUse edit, append, patch, or shell command can modify or delete a committed `tests/ground-truth/**` fixture on a feature branch without being denied, or
- existing callers of `scripts/mutation_survivors.py` without `killed_by` or `--min-black-box-kill-rate` observe any change in exit status or stdout format.

## Considered options

- **Require a third-party AST/parser library for non-Python test files.** Rejected: Ratchet ships zero runtime dependencies (`dependencies = []`, stdlib-only Python >= 3.11); a comment- and string-aware brace-block parser covers all four tautology classes deterministically without adding dependencies or naming stack tools.
- **Allow additive appends to committed `tests/ground-truth/**` files like `tests/contracts/**`.** Rejected: ground-truth fixtures are golden reference datasets (JSON, snapshots, recordings) where even appending lines changes parsed structure or expected outputs; immutability once committed prevents silent oracle drift while still allowing brand-new fixture files.
- **Make `scripts/mutation_survivors.py` require `killed_by` on every mutant record.** Rejected: existing mutation-tool adapters and adopted repositories emit JSONL records without `killed_by`; making `killed_by` and `--min-black-box-kill-rate` strictly opt-in preserves 100% backward compatibility while enabling holdout kill-rate ratcheting wherever adapters report killing test paths.
- **Put the new anti-tautology checks inside `scripts/conformance.py` or `skills/method/application-types.toml`.** Rejected: isolating the static analyzer, oracle-independence check, and verifier-mutation check in `scripts/anti_tautology.py` keeps the module independently composable via `scripts/ratchet_run.py` and avoids unnecessary coupling with repository conformance rules.
