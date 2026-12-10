# Ratchet

This repository holds the `ratchet` plugin itself: harness-enforced PreToolUse guards, zero-dependency gate scripts, workflow definitions, skills, and adoption templates.

This repository follows the Ratchet method.

- **What must be true before a merge?** `ratchet`: load the `ratchet:method` skill before any work. It is the contract this file assumes: tiered deterministic gates, a ratchet that only rises, guard paths the harness protects, disputes, records and the feature pipeline. This file holds only what the method leaves to the project.

## Entry points

- `just tier0` — fast static shape checks (`lint`, `types`, `validate`, `parse-workflow`, `parse-adapters`).
- `just check` — runs `tier0_gates` first (`--first {{tier0_gates}}`), then `tier1_gates` (`test`, `conformance-self-test`, `lowered-smoke`, `bite`).
- `just check-fast` — `check` with `--fail-fast`.
- `just conformance-self-test` — verifies pristine adoption templates pass and every conformance mutation bites.
- `just bite` — verifies built-in plugin guards and scripts bite on planted faults.
- `just lowered-smoke` — verifies threshold-lowering checks bite.

## Non-negotiable invariants

1. **100% statement and branch coverage:** `pyproject.toml` sets `branch = true` and `fail_under = 100` across `scripts/`, `hooks/`, and `evals/first-hour/first_hour/`. Every new branch must be exercised by tests.
2. **Zero prose comments and zero unread docstrings:** `hooks/tests/test_no_prose_comments.py` fails CI on any `#` prose comment or unread module docstring in `hooks/` or `scripts/` (including tests). Use `# noqa:` or `# pragma:` directives with `-- <reason>` only when strictly required.
3. **Strict static checks:** `uv run ruff check` (`select = ["ALL"]`), `uv run ruff format --check`, and `uv run ty check` must pass with zero diagnostics. Scripts starting with `#!/usr/bin/env python3` must be executable (`chmod +x`).
4. **Zero runtime dependencies:** `pyproject.toml` declares `dependencies = []` and `requires-python = ">=3.11"`. All code under `hooks/` and `scripts/` must use the Python standard library only.
5. **Never push directly to `main`:** develop on a feature branch, open a pull request, and wait for full CI (all 12 shards + combined coverage + `gates` + `validate`) to pass.
6. **Releases:** bump `.claude-plugin/plugin.json`, update `.claude-plugin/marketplace.json` `ref` to `v<ver>`, and add a `## <ver>` section in `CHANGELOG.md` in a release PR (`scripts/release.py`). Merging to `main` triggers `.github/workflows/release.yml`.

## Repository layout

- `hooks/ratchet_guards/` — PreToolUse and SessionStart guard engine (Claude Code, Antigravity, Codex, Pi, OpenCode).
- `scripts/` — stack-agnostic gate, scheduling, sharding, conformance, merge-judge, and upgrade scripts.
- `skills/` — method reference (`skills/method/`), adoption templates (`skills/adopt/templates/`), and workflow skills.
- `workflows/` — feature pipeline (`pipeline.js` and Antigravity `pipeline.py` wrapper).
- `docs/adr/` — numbered Architecture Decision Records.
