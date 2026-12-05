---
status: accepted
---
# Run pytest on pinned Python 3.14 and guard the 3.11 floor statically

Supersedes ADR 0038. Keeps ADR 0007's Python 3.11 runtime floor.

Relaxes: ceilings.seconds.test-floor from 120 to removed

## Decision

1. **Run the pytest suite once, on the pinned Python 3.14 interpreter (`just test`):** remove the duplicate `test-floor` Python 3.11 gate from `justfile`, `quality/thresholds.toml`, `AGENTS.md`, `README.md`, and `.github/workflows/ci.yml`.
2. **Guard the Python 3.11 floor statically on every commit:** `pyproject.toml` keeps `requires-python = ">=3.11"`, `ruff` keeps `target-version = "py311"`, and `ty` keeps `python-version = "3.11"` (checking against Python 3.11 stdlib stubs in ~3 seconds during Tier 0 `lint` and `types`).

## Considered options

- **Keep running `test-floor` on Python 3.11 locally and in CI:** rejected. Doubles local and CI test wall-clock and runner load while `ty` (`python-version = "3.11"`) and `ruff` (`target-version = "py311"`) already reject post-3.11 syntax and stdlib APIs statically on every commit.
- **Raise the runtime floor to Python 3.14 everywhere (superseding ADR 0007):** rejected. GitHub Actions `ubuntu-latest` and older workstations still ship Python 3.12 or 3.11 as `/usr/bin/python3`, so keeping static 3.11 compatibility preserves zero-install hook execution on those hosts.

## Refutation criterion

This decision is wrong if a hook or gate script passes `lint`, `types`, and `test` on Python 3.14 yet fails with a Python 3.11–3.13 incompatibility on an adopted repository or `ubuntu-latest` runner.
