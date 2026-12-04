# ADR 0115: Feature-branch rebase and lease-push guard ergonomics

- Status: Accepted
- Date: 2026-12-04

## Context

Live session transcript audits across consumer repositories surfaced recurring PreToolUse guard false positives on routine feature-branch maintenance:
1. `git rebase --onto main <oldbase> <feature-branch>` (and `git rebase main <feature-branch>`) was denied with `default-ref` whenever the checkout was currently on `main`, even though Git checks out `<feature-branch>` and moves only that feature branch, never `main`.
2. `git push --force-with-lease` (and `--force-if-includes`) after rebasing a feature branch was unconditionally denied with `force-push`, forcing manual human intervention on routine rebases that touched no guard paths.

## Decision

1. **Named feature-branch rebase (`hooks/ratchet_guards/refmoves.py`).**
   - `rebase` only checks `guard.on_main` when no target branch operand is given or when the named target is `HEAD` / `@`. When an explicit non-default target branch is named, `_writes` still blocks any protected or default branch while allowing feature-branch rebases.
2. **Fail-closed `--force-with-lease` on clean feature branches (`hooks/ratchet_guards/git.py`, `context.py`, `hook.py`).**
   - Keep unconditional `force-push` denials for `-f`, `--force`, `--mirror`, `+refspec`, default-branch targets, `--all`/`--branches`, redirected/unsettled/unread contexts, `awaiting_final` branches, unadopted checkouts, and any feature branch that modified a guard path since its merge base.
   - Allow `--force-with-lease` / `--force-if-includes` only on a settled, non-default, adopted feature branch whose `merge-base..HEAD` diff touches zero paths in the committed `guards/manifest.toml`.

## Consequences

- **Positive:** Eliminates false-positive denials on routine feature-branch rebases and post-rebase `--force-with-lease` pushes without human intervention.
- **Security preserved:** Default-branch pushes, destructive force-pushes (`-f`/`--force`/`+`), and lease pushes on any branch with guard-path edits remain strictly denied (fail-closed on any unreadable git state).
