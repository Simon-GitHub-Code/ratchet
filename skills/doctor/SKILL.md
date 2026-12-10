---
name: doctor
description: Run fast deterministic health checks for Ratchet pin caches, hook latency, companions, CI-watch locks, and orphan worktrees, with optional pin cache repair and pruning.
disable-model-invocation: true
---

# Doctor

`/ratchet:doctor` checks local Ratchet runtime health in under two seconds and prints a pass/warn/fail table with exact next actions.

## Steps

1. **Run the health check.** Run this in one Bash call (add `--repair-pins`, `--prune-pins`, or `--json` when requested by the owner):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/doctor.py" --root .
   ```

   It checks five areas:
   - **`pin-cache`:** verifies that the pinned release in `docs/process/binding.md` (or `.ratchet/version`) exists and matches its tree in `~/.ratchet/versions/` (`--repair-pins` repairs from a matching local copy; `--prune-pins` removes unreferenced stale versions).
   - **`hook-latency`:** times benign invocations of `hooks/guard.py` and `hooks/ci_watch.py` and flags slow or failing probes.
   - **`companions`:** checks installed optional companion plugins, slug/playbook health, and user `~/.ratchet/config.toml` plus repository advisory `ratchet.toml` `[companions]` status via `scripts/companions.py`; flags missing configured `worker_preamble_files` as advisory notes and prints a copy-pasteable `~/.ratchet/config.toml` discovery snippet (`scripts/companions.py --discover`) only when unconfigured companion plugins are detected on disk (silent standalone).
   - **`ci-watch`:** inspects `<git-common-dir>/ratchet-ci-watch.json` and stale `.lock` files.
   - **`worktrees`:** lists prunable or temporary linked git worktrees belonging to this repository.

   Done when you hold the doctor report.

2. **Relay the report.** Print the summary line and pass/warn/fail table verbatim, highlighting any `fail` or `warn` action lines and the exact command for each.
   - When the owner asked for `--repair-pins` or `--prune-pins`, confirm which pin cache entries were repaired or pruned.
   - End by running `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root .` in one Bash call and printing its lines as they are.
