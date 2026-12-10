---
name: help
description: Context-aware Ratchet command guide grouped by lifecycle stage, with workflow map, per-command examples, companion status, and Method vs Safety mode indicator.
disable-model-invocation: true
---

# Help

`/ratchet:help` prints a concise, context-aware guide to Ratchet commands, the lifecycle workflow map, active companion status, and whether this repository is in Ratchet Method or Ratchet Safety mode.

This command is read-only.

## Steps

1. **Run the help guide.** Run this in one Bash call (add `--command <name>` when the owner asked about a specific command such as `/ratchet:help doctor`):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/help_cmd.py" --root .
   ```

   Done when you hold the command guide output.

2. **Relay the guide.** Print the output cleanly. When the owner asked about a specific command, relay its usage, examples, and related commands directly.
