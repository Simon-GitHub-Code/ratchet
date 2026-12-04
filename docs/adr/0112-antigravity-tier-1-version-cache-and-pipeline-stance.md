---
status: accepted
---
# Antigravity Tier-1 support, local release cache, and pipeline stance

Amends ADR 0068.

Single-folder plugin harnesses such as Antigravity (`agy`) overwrite `~/.gemini/config/plugins/ratchet/` in place on upgrade and provide no `SubagentStart` hook. As a result, upgrading `agy` broke every repository pinned to an earlier release on machines without a Claude Code version cache, forced `plugin_choice` in consumer `justfile`s to hash dozens of older cached directories alphabetically on every `just` invocation (measured at 4.20s on pinned-behind repositories versus 0.23s on current pins), and left subagents spawned through `workflows/pipeline.py` without `## The stance`.

## Decision

1. **Ratchet-managed local version cache (`~/.ratchet/versions/<version>`).** On `SessionStart`, `hooks/ratchet_guards/session.py` (`cache_release`) snapshots any non-git installed release copy of Ratchet into `~/.ratchet/versions/<version>` (overrideable via `RATCHET_VERSIONS_DIR`) atomically when that version is not yet cached. When the active install does not match a repository's pinned tree id, `record_plugin` points `.git/ratchet-plugin` at the verified cached copy when present.
2. **Locked cache path.** `hooks/ratchet_guards/manifest.py` adds `~/.ratchet/versions` and `~/.ratchet/versions/**` to the locked `plugin` guard group so agents cannot modify cached releases.
3. **Direct version lookup and hook-probe short-circuit in `plugin_choice`.** `skills/adopt/templates/justfile` parses both the pinned version and tree id from `docs/process/binding.md`, searches `~/.ratchet/versions` ahead of harness caches, checks `$root/$want_ver` before scanning sibling directories alphabetically, and exits immediately when `RATCHET_HOOK_PROBE` is set.
4. **Pipeline stance injection for Python-workflow harnesses.** `workflows/pipeline.py` loads `## The stance` from `skills/method/SKILL.md` and prepends it to every subagent prompt by default (`inject_stance=True`), closing the missing `SubagentStart` gap on Antigravity.
5. **Tier-1 harness documentation.** `README.md` and `docs/harness/antigravity.md` record Antigravity as supporting the feature pipeline via `workflows/pipeline.py`, the local release cache, and verified live `agy` usage.

## Refutation criterion

This decision is wrong if:
- upgrading `agy` in place breaks a repository pinned to a previously seen release on a machine with no Claude Code cache,
- `just --evaluate plugin_choice` still scales linearly with the number of older cached versions when `$root/$want_ver` matches,
- any subagent spawned via `workflows/pipeline.py` starts without `## The stance`, or
- an agent can edit files under `~/.ratchet/versions/**` through a guarded tool call.

## Considered options

- **Keep Claude Code as the sole Tier-1 harness and rely on `~/.claude/plugins/cache` as fallback.** Rejected: live fleet usage runs predominantly on `agy`, and single-harness machines (`factory-old`) lack Claude's cache entirely.
- **Drop local tree pinning on Antigravity and run whichever version is installed.** Rejected: weakens ADR 0068's guarantee that local gates match CI's pinned release.
