# Ratchet in Claude Code

Claude Code is the home harness. Everything in the plugin is written for it, and the other harness pages map from here.

## Install

Ratchet runs standalone with zero required plugin dependencies:

```bash
claude plugin marketplace add Simon-GitHub-Code/ratchet
claude plugin install ratchet@ratchet
```

Optional companion plugins (install any subset you want):

```bash
claude plugin marketplace add mattpocock/skills
claude plugin marketplace add michael-denyer/pstack-claude
claude plugin marketplace add pbakaus/impeccable
```

The marketplace entry names the latest release's tag, so the plugin installs from that release, never from the default branch (ADR 0068). `claude plugin list` shows each installed plugin with its marketplace and version.

## The guard

Nothing to wire. `hooks/hooks.json` registers `hooks/ratchet-hook.sh` for all five lifecycle events (`PreToolUse`, `PostToolUse`, `Stop`, `SessionStart`, and `SubagentStart`). `hooks/ratchet-hook.sh` resolves the compiled `ratchet` binary (`RATCHET_BIN` -> `~/.ratchet/bin/<version>/<target>/ratchet` -> `PATH` -> SHA-256 verified release download) and execs `ratchet hook <event>`, failing closed with exit `2` on `pre-tool` if the binary is unavailable.

## Names

| In the skills | Here |
| --- | --- |
| `ratchet` CLI | resolved via `hooks/ratchet-hook.sh --resolve` or `PATH` |
| `${CLAUDE_SKILL_DIR}` | set by Claude Code to the skill's folder |
| `${CLAUDE_PLUGIN_ROOT}` | set by Claude Code to the plugin's install folder |
| `disable-model-invocation: true` | the Skill tool refuses it to an agent, in the main session and in every subagent, with the instruction not to reproduce it another way |
| the question tool | `AskUserQuestion`, up to four questions per dialog |
| subagents | `Agent`; a plugin's agent types by their full name |
| the plugin cache | `~/.claude/plugins/cache/<marketplace>/<plugin>/<version>/` |
| `/ratchet:init`, `/ratchet:adopt`, `/ratchet:feature`, `/ratchet:spec`, `/ratchet:safeguard`, `/ratchet:architecture`, `/ratchet:next` | as written |

## What is Claude Code only

`workflows/pipeline.js` runs on the Workflow tool. On any harness with subagents, the pipeline's roles and sight lines are in `skills/method/pipeline.md`.
