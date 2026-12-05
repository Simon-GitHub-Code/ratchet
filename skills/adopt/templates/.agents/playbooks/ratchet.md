---
when: Building, fixing, opening a PR, or shipping inside a Ratchet-adopted repository.
extends: [feature, bug-fix, opening-a-pr, shipping]
---

# Ratchet repository rules for poteto-mode

Ratchet owns the deterministic gates, PreToolUse guards, branch and PR shape, architecture boundaries, and merge rule in this repository. Where a bundled `poteto-mode` playbook conflicts with Ratchet, follow these overrides:

- **Before** "`architect` for the shape.": Read `docs/process/binding.md` (`## Architecture`, `## Gates`, `## Speed`) and any ticket `## Conjecture`. Place every new file in its declared part and respect dependency direction. Use `mattpocock-skills:tdd` (never pstack's `tdd` skill) for vertical-slice TDD.
- **Replace** "Rebase into small, ordered commits. Stack follow-ups.": Keep one branch per pull request off `origin/<default>` (no stacked PRs and no rebasing pushed commits). Run `just check-push` on forge-backed repositories (or `just check` locally when there is no forge) before pushing.
- **Replace** "See the **tdd** skill for the failing-test-first cadence when the bug has a cheap local test path. Skip it when the test would be expensive, integration-heavy, or unclear.": Use `mattpocock-skills:diagnosing-bugs` for root-cause isolation and `mattpocock-skills:tdd` so a failing regression test proves the bug before the fix lands.
- **Replace** "Rebase into small, landable commits. Run `/deslop` over the diff before commit.": Rely on Ratchet's `just tier0` and `comments` gate (do not run `no-comments` or add `HOLD` comments, which fail zero-prose-comment checks). Keep commits linear on the branch; do not rebase pushed history.
- **Replace** "Body: a one-minute briefing under 40 lines with these `##` headings in order, dropping empty ones: `## Why`, `## What changed`, `## Scope`, `## Tradeoffs` (only rejected alternatives a reviewer would otherwise ask about), `## Blast Radius`, `## Verification`.": Format the PR body with `mattpocock-skills:pr` (`Summary`, `Evidence`, `Merge Danger`) plus the repository's `.github/pull_request_template.md` sections and the `just check-push` / `just check` result. Keep `--title` to `type(scope): summary` (`<= 72` chars, no trailing period).
- **Replace** "Stack follow-ups by base branch.": Base every PR on the repository's default branch (`main`). Open PRs ready (`draft: false`).
- **Replace** "Land bottom-up, one PR at a time.": Never run `gh pr merge` or arm `--auto` in a Ratchet repository. Wait for CI and let Ratchet's merge workflow (`merge_ready.py`) land agent-eligible PRs, or hand owner-routed PRs (guard paths, changes over the autonomous ceiling, new surfaces) to the owner with `just merge-ready --head <branch>`.
