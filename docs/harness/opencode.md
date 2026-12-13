# Ratchet in OpenCode

OpenCode reads `AGENTS.md` and discovers skills from `.opencode/skills/`, `~/.config/opencode/skills/` and the Claude-compatible `.claude/skills/` paths. It loads TypeScript plugins from `.opencode/plugins/` and `~/.config/opencode/plugins/`.

## Install

```bash
git clone https://github.com/Simon-GitHub-Code/ratchet ~/.config/opencode/ratchet
~/.config/opencode/ratchet/hooks/ratchet-hook.sh --resolve
mkdir -p ~/.config/opencode/plugins
sed "s|__RATCHET_PLUGIN_ROOT__|$HOME/.config/opencode/ratchet|g" \
  ~/.config/opencode/ratchet/adapters/opencode/ratchet-guard.ts \
  > ~/.config/opencode/plugins/ratchet-guard.ts
npx skills@latest add Simon-GitHub-Code/ratchet -a opencode
```

Optional companion skills:

```bash
npx skills@latest add mattpocock/skills -a opencode
```

## The guard

`adapters/opencode/ratchet-guard.ts` is an OpenCode plugin. Its `tool.execute.before` handler maps `bash`, `edit` and `write` to `Bash`, `Edit` and `Write`, invokes `hooks/ratchet-hook.sh pre-tool --format opencode` (or `$RATCHET_BIN hook pre-tool --format opencode` directly), and throws on `deny`.

- **`ask`:** OpenCode has no way for a plugin to hand a call to the owner, so `ask` also throws, with the reason and "run it yourself". Each `ask` case (merge in an unadopted repo, agent-ready label, CI workflow or agent-instruction write, unreadable shell command) belongs to the owner.
- **A guard path change on a branch** gets no verdict, so an agent here makes it as in any other harness.
- **A guard that cannot run** throws too: fail closed, as in Claude Code.

## Names

| In the skills | Here |
| --- | --- |
| `ratchet` CLI | resolved via `~/.config/opencode/ratchet/hooks/ratchet-hook.sh --resolve` or `PATH` |
| `${CLAUDE_SKILL_DIR}` | the skill folder under the skills directory the installer chose |
| `${CLAUDE_PLUGIN_ROOT}` | `~/.config/opencode/ratchet` |
| `disable-model-invocation: true` | no such flag. The agent reads the skill as a document |
| the question tool | none for plugins. The model asks in plain text |
| subagents | OpenCode agents. Otherwise the pipeline by hand from `skills/method/pipeline.md` |
| `claude plugin list` | the `plugin` array in `opencode.json` and the plugin directories |

## Verified

Adapter syntax and hook wire-format behavior are tested via `just parse-adapters` and the compiled `ratchet hook pre-tool --format opencode` unit suite.
