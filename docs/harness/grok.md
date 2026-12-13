# Ratchet in Grok

Grok installs Claude Code plugins directly and speaks the same hook JSON. Its tool names differ from Claude's, so the compiled `ratchet hook` engine translates them directly; no adapter file is needed.

## Install

Ratchet runs standalone with zero required dependencies:

```bash
grok plugin install Simon-GitHub-Code/ratchet --trust
```

Optional companion plugins (install any subset you want):

```bash
grok plugin install "michael-denyer/pstack-claude#plugins/pstack" --trust
grok plugin install mattpocock/skills --trust
grok plugin install "pbakaus/impeccable#plugin" --trust
```

`--trust` activates a plugin's hooks. Without it Grok shows the source and stops.

`grok plugin list` shows what is installed. `/ratchet:init` detects whichever optional companions are installed, never auto-installs missing ones without asking, and reports installed vs missing optional companions in its hand-over.

## The guard

Grok loads `hooks/hooks.json` and runs `hooks/ratchet-hook.sh`, which resolves the compiled `ratchet` binary and execs `ratchet hook <event>` (~3 ms median `pre-tool` latency). It honours `hookSpecificOutput.permissionDecision` of `deny` and `ask` with `permissionDecisionReason`. Grok also reads `~/.claude/settings.json` hooks and `.claude/skills/`, so a repository adopted under Claude Code carries its permission rules here too.

Grok's hook input carries its own tool names:

- `run_terminal_command`, with `command`.
- `search_replace` and `write`, with `file_path`.
- `hashline_edit`.

The Cursor preset uses `Shell`, `StrReplace`, `Write` and `EditNotebook`, with the file in `path`.

`ratchet hook pre-tool` judges each as the canonical tool it stands for, and `hooks/hooks.json` lists Grok's names in the matcher.

## Names

| In the skills | Here |
| --- | --- |
| `ratchet` CLI | resolved via `hooks/ratchet-hook.sh --resolve` or `PATH` |
| `${CLAUDE_SKILL_DIR}` | the skill folder under `~/.grok/installed-plugins/<plugin>/skills/<name>/` |
| `${CLAUDE_PLUGIN_ROOT}` | the plugin folder under `~/.grok/installed-plugins/` |
| `disable-model-invocation: true` | read the `SKILL.md` and follow it |
| the question tool | Grok's question tool when the session has one. Otherwise ask in plain text |
| subagents | Grok subagents, with `plugin-name:agent-name` for plugin agents |
| the plugin cache | `~/.grok/installed-plugins/<id>/`. `~/.grok/installed-plugins/registry.json` maps names to folders |
| `claude plugin list` | `grok plugin list` |
| `/ratchet:init` | `/ratchet:init` (plugin commands keep their prefix) |

## Verified

- Grok 1.0.77+: `PreToolUse` denials on `git push --force`, `search_replace`, and `write` on locked files verified live; `hooks/ratchet-hook.sh` and `ratchet hook` match Grok's JSON wire format.
