---
name: status
description: Show a compact Ratchet dashboard with current branch, method vs safety mode, open PR and CI status, owed upgrades, open disputes, active ceilings, and ticket queue summary.
disable-model-invocation: true
---

# Status

`/ratchet:status` prints a compact, read-only dashboard of the current repository in under one second.

## Steps

1. **Collect the dashboard.** Run this in one Bash call (add `--offline` if there is no network access, or `--json` when structured output is requested):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/status.py" --root .
   ```

   Done when you hold the dashboard output.

2. **Relay the dashboard.** Print the output as it is, and name the single clearest follow-up command if anything needs attention (for example `/ratchet:dispute` for open disputes, `/ratchet:upgrade` for a newer plugin, `/ratchet:drain` for multiple ready tickets, or `/ratchet:next` for the full route).
