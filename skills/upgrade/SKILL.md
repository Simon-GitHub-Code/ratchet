---
name: upgrade
description: Upgrade a repository's pinned Ratchet plugin release on a dedicated branch, apply template and workflow updates, repair or prune pin caches, and hand off owed rows to /ratchet:fill.
disable-model-invocation: true
---

# Upgrade Ratchet

`/ratchet:upgrade` moves a repository cleanly to the newer Ratchet plugin release on a dedicated branch, keeps `~/.ratchet/versions/` healthy, and settles owed rows. Load the `ratchet:method` skill first.

## Steps

1. **Inspect current state and pin health.** Run in one Bash call:

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/doctor.py" --root .
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/plugin_pin.py" --root .
   ```

   - Ensure the working tree is clean on the default branch before creating the upgrade branch. If dirty, report the uncommitted files and stop.
   - Switch to a dedicated upgrade branch (`git switch -c chore/ratchet-upgrade`).

   Done when you are on a clean upgrade branch and know the pinned and active versions.

2. **Apply the upgrade.** Run `upgrade.py --apply` on the upgrade branch:

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/upgrade.py" --apply --root .
   ```

   Relay what `upgrade.py` moved (binding pin, workflow refs, permission rules, recipes, and any newly owed rows).

   Done when `upgrade.py --apply` has finished.

3. **Repair and prune pin caches.** Ensure `~/.ratchet/versions/<ver>` holds the pinned release cleanly, and prune stale unreferenced versions when requested or when older versions remain unused:

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/doctor.py" --root . --repair-pins --prune-pins
   ```

   Done when the pin cache check passes.

4. **Check what is owed.** Run:

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/owed.py" --root . --fill-first
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/owed.py" --root .
   ```

   - If `--fill-first` lists rows, follow `/ratchet:fill` on the same upgrade branch (or note `/ratchet:fill` as the immediate next step if the owner wants the pin move landed first), then rerun `upgrade.py --apply` so settled entries drop from `quality/owed.toml`.

   Done when owed status is known and any fill-first work is completed or noted.

5. **Verify and land.** Run the binding's `check` entry point, commit on the upgrade branch, and open a pull request (or run `just merge <branch>` when there is no forge). Guard-path updates route to the owner's merge.

6. **End with the route.** Run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root .` in one Bash call and print its lines as they are.
