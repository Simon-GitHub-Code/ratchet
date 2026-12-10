---
status: accepted
---
# Reusable GitHub Actions workflows and compact caller templates

Amends ADR 0024, ADR 0077, and ADR 0088.

Adopted repositories previously copied over 500 lines of GitHub Actions YAML across `.github/workflows/ci.yml`, `.github/workflows/deep.yml`, and `.github/workflows/merge.yml`. Every CI evolution in Ratchet — `already_proven.py`, `ci_jobs.py`, `pages_lane.py`, `forge_runs.py loop`, `bite-all` shard-timing merges, and `merge_ready.py --deep` — required multi-hundred-line template diffs and fragile line-matching auto-edits in `scripts/conformance.py` and `scripts/upgrade.py`.

At the same time, existing adopted repositories still run those copied workflows and must not break before `v1.0.0`.

## Decision

1. **Ship three stack-agnostic reusable GitHub Actions workflows in `.github/workflows/`:**
   - `.github/workflows/reusable-ci.yml` (`on: workflow_call`): accepts typed inputs (`ratchet_ref`, `runner`, `setup_command`, `tier0_recipe`, `tier1_recipe`, `cache_path`, `cache_key_files`, `timeout_minutes`) and runs `proven`, `shape` (including `ci_jobs.py` / `pages_lane` and `ci-base` artifact upload), `tier0`, `tier1`, `tier1-long`, and `loop`.
   - `.github/workflows/reusable-deep.yml` (`on: workflow_call`): accepts typed inputs (`ratchet_ref`, `runner`, `setup_command`, `cache_path`, `cache_key_files`, `timeout_minutes`) and runs `shape` (`ci_jobs.py --deep` + `--shard-check`), `tier2`, `tier2-long`, and `speaks` (bite-timing merge, `forge_runs.py speaks`, and `merge.yml` dispatch).
   - `.github/workflows/reusable-merge.yml` (`on: workflow_call`): accepts typed inputs (`ratchet_ref`, `runner`, `pr_number`), preserves the `workflow_run` / `workflow_dispatch` guard, runs `scripts/merge_ready.py --deep` with least-privilege job permissions (`contents: write`, `pull-requests: write`, `issues: write`, `actions: write`), and merges autonomously only on `merge: agent`.
   Every external `uses:` inside the three reusable workflows is pinned to a 40-character commit SHA with a version comment and passes `actionlint` and `scripts/pins.py`.
2. **Ship compact (under 20-line) caller templates alongside the existing copied templates.** Add `skills/adopt/templates/reusable/.github/workflows/{ci,deep,merge}.yml` calling `Simon-GitHub-Code/ratchet/.github/workflows/reusable-{ci,deep,merge}.yml@<ratchet-sha>` with `with.ratchet_ref: "<ratchet-sha>"`, least-privilege `permissions`, and `concurrency`. Leave `skills/adopt/templates/.github/workflows/{ci,deep,merge}.yml` intact until `v1.0.0` so existing adopted repositories and their upgrade paths remain 100% green.
3. **Teach `scripts/plugin_pin.py`, `scripts/conformance.py`, and `scripts/upgrade.py` to enforce and upgrade reusable callers atomically.**
   - `scripts/plugin_pin.py` extracts and rewrites both the `uses:` `@<ref>` and `with.ratchet_ref` alongside legacy `repository:` / `ref:` checkouts.
   - `scripts/conformance.py` recognizes valid reusable callers for `ci.yml`, `deep.yml`, and `merge.yml`, verifies top-level least-privilege `permissions`, `concurrency` (with `cancel-in-progress: false` on `deep.yml`), presence and exact match of `with.ratchet_ref`, 40-character SHA pinning matching `docs/process/binding.md`, and caller triggers/permissions on `merge.yml`.
   - `scripts/upgrade.py --apply` bumps both `uses:` `@<sha>` and `with.ratchet_ref` in a single pass, diffs reusable callers against `skills/adopt/templates/reusable/.github/workflows/`, and suppresses legacy copied-YAML opt-ins for reusable callers.

## Refutation criterion

This decision is wrong if:

- any of `.github/workflows/reusable-{ci,deep,merge}.yml` fails `actionlint` or `scripts/pins.py`,
- a pristine repository using the compact caller templates under `skills/adopt/templates/reusable/.github/workflows/` fails `scripts/conformance.py`,
- a reusable caller with an unpinned ref (`@main`), drifted SHA, mismatched `ratchet_ref`, missing `ratchet_ref`, missing `permissions`, or missing `concurrency` passes `scripts/conformance.py`,
- `scripts/upgrade.py --apply` leaves `uses:` and `ratchet_ref` out of sync on a reusable caller, or
- any existing repository using the legacy copied workflow templates breaks under `scripts/conformance.py` or `scripts/upgrade.py` before `v1.0.0`.

## Considered options

- **Replace `skills/adopt/templates/.github/workflows/{ci,deep,merge}.yml` in place immediately.** Rejected: existing adopted repositories (`morpheus`, `engram`, `kiuas`, `video-studio`) still run the copied workflows with inline toolchain steps; replacing the legacy templates before `v1.0.0` would disrupt upgrades and break template-diff diagnostics for those repositories.
- **Accept `ratchet_ref` implicitly from `github.workflow_sha` without passing `with.ratchet_ref`.** Rejected: GitHub Actions does not expose a guaranteed cross-repository caller pin variable for nested `actions/checkout` steps inside a called workflow, so passing `with.ratchet_ref` explicitly and enforcing equality with `uses:` `@<sha>` in `conformance.py` guarantees one pinned commit for both the workflow definition and the checked-out Ratchet scripts.
- **Require `actions: read` instead of `actions: write` on `reusable-merge.yml`.** Rejected: merges executed with `GITHUB_TOKEN` do not trigger `on: push` workflows on GitHub, so `reusable-merge.yml` must dispatch `deep.yml` after an autonomous merge (ADR 0077), which requires `actions: write`.
