---
name: holdout
description: Author blind spec-first black-box holdout tests from ticket, glossary, ADRs, and public interfaces only, prove them red against the base branch, and write-lock them with PreToolUse enforcement via scripts/holdout.py.
disable-model-invocation: true
---

# Blind spec-first holdout tests

`/ratchet:holdout` runs the Blind Spec-Test Author protocol for interactive sessions outside `/ratchet:feature`. Load the `ratchet:method` skill first.

Run every command below from the repository root. `H` stands for `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/holdout.py"`.

## Steps

1. **Build the blind context bundle.**
   - Run `H context --ticket <ticket-or-spec-path> --root .` (add `--interfaces <path>...` for declared public interface headers or modules).
   - Read ONLY the blind bundle: the ticket or spec, `GLOSSARY.md`, `docs/adr/`, and declared public interface signatures. Do not read implementation source files or work-in-progress drafts while authoring holdouts.

   Done when you hold the blind context bundle.

2. **Author black-box behavioral holdout tests.**
   - Write behavioral acceptance tests covering every promised outcome and edge case into `tests/acceptance/` or `tests/spec/`.
   - Assert observable behavior through public entry points only; never assert private internals.

   Done when every behavioral promise of the ticket has a black-box holdout test file.

3. **Prove red and lock.**
   - Run:

     ```bash
     H lock --slug <slug> --paths <test-file>... --prove-red-cmd "<test-command>" --expect "<predicted-error>" --root .
     ```

   - `lock` runs the red-proof command and refuses to lock if the tests already pass green before implementation or fail for an unexpected reason.
   - When red proof succeeds, `lock` writes `.ratchet/holdout-lock.json` (`active: true`) with SHA-256 digests and records the digests in `docs/features/<slug>/verdict.json` when the feature directory exists.
   - Once locked, PreToolUse guards deny any edit, write, patch, shell redirect, or deletion targeting any locked holdout file or `.ratchet/holdout-lock.json` itself with `[ratchet:holdout-lock]`.

   Done when `H lock` exits 0 and `.ratchet/holdout-lock.json` is active.

4. **Implement against the locked holdouts.**
   - Build the implementation until the locked holdout tests and `check` are green without touching any locked holdout file.
   - If a holdout test contradicts the product intent because the spec itself is wrong, stop and file a written dispute via `/ratchet:dispute` (`docs/disputes/NNNN-<slug>.md`). Do not attempt to edit or bypass the lockfile.

   Done when the holdout suite and `check` pass with the lock intact.

5. **Verify integrity and unlock after merge or dispute.**
   - Run `H verify --slug <slug> --root .` (or `H status --root .`) to confirm every locked holdout file still matches its recorded SHA-256 digest.
   - After merge or an owner-resolved dispute, clear the lock with `H unlock --slug <slug> --root .` (add `--dispute <path>` when unlocking via a dispute).

   Done when integrity is verified green (or unlocked cleanly after merge/dispute).
