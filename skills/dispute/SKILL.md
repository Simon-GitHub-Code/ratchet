---
name: dispute
description: List, inspect, and resolve open Ratchet dispute records under docs/disputes/, preserving the dispute format and recording the owner's outcome.
disable-model-invocation: true
---

# Disputes

`/ratchet:dispute` lists, inspects, and resolves dispute records under `docs/disputes/*.md`. Load the `ratchet:method` skill first and read [guards.md](../method/guards.md#disputes) for the dispute rules.

## Steps

1. **List open disputes** (default when invoked with no arguments):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/dispute.py" --root . list
   ```

   Add `--all` to include already-resolved disputes, or `--json` for structured output.

   Done when you hold the list of disputes.

2. **Inspect a specific dispute** (`/ratchet:dispute show <id>`):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/dispute.py" --root . show <id>
   ```

   Present the gate named, the exact failure, the argument, the options, and the recommendation concisely.

   Done when the owner has the full dispute details.

3. **Resolve a dispute** (`/ratchet:dispute resolve <id> ...`, only when the owner states the outcome and reason):

   ```bash
   python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/dispute.py" --root . resolve <id> --outcome <upheld|rejected> --resolution "<reason>" --link "<adr-or-pr>"
   ```

   - **Upheld:** record the outcome and link. When upholding relaxes a rule or contradicts an existing decision, write an ADR under `docs/adr/` on a branch of its own. Any guard-path change lands on a branch merged by the owner.
   - **Rejected:** record the outcome and reason, then fix the code to satisfy the gate.

   Done when the dispute record is updated cleanly.

4. **End with the route.** Run `python3 -E -s -B -X pycache_prefix=/nonexistent/ratchet-no-bytecode "${CLAUDE_PLUGIN_ROOT}/scripts/route.py" --root .` in one Bash call and print its lines as they are.
