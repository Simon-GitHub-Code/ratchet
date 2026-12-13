# Ratchet in Codex

Codex installs plugins from git marketplaces that carry `.claude-plugin/plugin.json`. Its hooks use the Claude Code event names and decision JSON.

## Install

Ratchet runs standalone with zero required plugin dependencies:

```bash
codex plugin marketplace add Simon-GitHub-Code/ratchet
codex plugin add ratchet@ratchet
```

Optional companion plugins:

```bash
codex plugin marketplace add mattpocock/skills && codex plugin add mattpocock-skills@mattpocock
codex plugin marketplace add michael-denyer/pstack-claude && codex plugin add pstack@pstack-claude
codex plugin marketplace add pbakaus/impeccable && codex plugin add impeccable@impeccable
```

`~/.codex/config.toml` lists installed plugins under `[plugins."name@marketplace"]`. Hooks need `[features] hooks = true`, which the owner adds by hand, since it switches the guard on. Once on, the guard denies an agent's edit of that file. Codex asks the owner to trust each hook source once.

## The guard

Codex's plugin manifest reader loads `hooks/hooks.json` natively from `~/.codex/plugins/cache/<marketplace>/ratchet/<version>/` with `${CLAUDE_PLUGIN_ROOT}` set. `hooks/hooks.json` invokes `hooks/ratchet-hook.sh`, which execs the compiled `ratchet hook <event>` binary (failing closed with exit `2` on `pre-tool` if missing).

- Its PreToolUse payload carries `tool_name`, `tool_input` and `cwd`.
- Shell tools are matched as `Bash` with `{ "command": ... }`.
- File edits arrive as `apply_patch` (matcher aliases `Write` and `Edit`). The compiled guard parses its patch headers for target paths.
- The reply is `hookSpecificOutput.permissionDecision` `deny` or `ask` with a reason.

Do not keep legacy Ratchet entries in `~/.codex/hooks.json` once Codex loads `ratchet@ratchet:hooks/hooks.json` natively: remove any old manual entries from `~/.codex/hooks.json` in your own shell so hooks do not fire twice.

## Names

| In the skills | Here |
| --- | --- |
| `ratchet` CLI | resolved via `hooks/ratchet-hook.sh --resolve` or `PATH` |
| `${CLAUDE_SKILL_DIR}` | the skill folder under `~/.codex/plugins/cache/<marketplace>/<plugin>/<version>/skills/<name>/` |
| `${CLAUDE_PLUGIN_ROOT}` | set by Codex for plugin hooks to `~/.codex/plugins/cache/<marketplace>/ratchet/<version>/` |
| `disable-model-invocation: true` | read the `SKILL.md` and follow it |
| the question tool | Codex's question tool when present. Otherwise ask in plain text |
| subagents | `spawn_agent` (hook alias `Agent`) |
| `claude plugin list` | `codex plugin list`, or the `[plugins]` tables in `~/.codex/config.toml` |
| `/ratchet:init` | the skill by name |

## Verified

Codex 0.171+:

- Loads `hooks/hooks.json` natively from `~/.codex/plugins/cache/<marketplace>/<plugin>/<version>/` with `${CLAUDE_PLUGIN_ROOT}` set and records trust hashes in `~/.codex/config.toml`.
- Default workspace-write sandbox mounts `.git` read-only and restricts network access, so install or cache the `ratchet` binary once in your shell (`hooks/ratchet-hook.sh --resolve`) for offline/sandboxed sessions.
