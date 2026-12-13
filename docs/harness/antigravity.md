# Ratchet in Antigravity

Antigravity's CLI (`agy`) installs a Claude Code plugin from its git URL and converts the plugin's hooks to its own `hooks.json`. Its hook JSON differs from Claude Code's, so the compiled `ratchet hook` engine translates it directly; no adapter file is needed.

## Install

```bash
agy plugin install https://github.com/Simon-GitHub-Code/ratchet
agy plugin list
```

`agy plugin list` should show `ratchet` as enabled. The plugin lands in `~/.gemini/config/plugins/ratchet/`, with its hooks in `hooks.json` there.

- Antigravity has no `SubagentStart` event, so the install skips that hook. The feature pipeline (`workflows/pipeline.py`) injects the compact `## The stance` card from `skills/method/SKILL.md` into every spawned role prompt directly.
- Antigravity overwrites `~/.gemini/config/plugins/ratchet/` in place on upgrade. On `SessionStart`, Ratchet snapshots each installed release once into `~/.ratchet/versions/<version>` (locked under the `plugin` guard group), and `hooks/ratchet-hook.sh` caches the SHA-256 verified `ratchet` binary under `~/.ratchet/bin/<version>/<target>/ratchet`.
- Ratchet runs standalone with zero required dependencies. `/ratchet:init` detects whichever optional companion plugins (`mattpocock-skills`, `pstack`, `impeccable`) are installed, never auto-installs missing ones without asking, and reports installed vs missing optional companions in its hand-over.

## Upgrade

```bash
agy plugin install https://github.com/Simon-GitHub-Code/ratchet
```

`agy plugin` has no separate `update` or `upgrade` subcommand. Running `agy plugin install` again replaces `~/.gemini/config/plugins/ratchet/` in place and regenerates its `hooks.json`.

## The guard

`hooks/hooks.json` runs `hooks/ratchet-hook.sh`, which resolves the compiled `ratchet` binary (via `RATCHET_BIN`, `~/.ratchet/bin/<version>/<target>/ratchet`, `PATH`, or SHA-256 verified release download) and execs `ratchet hook <event>`. If the binary is missing, `pre-tool` fails closed with exit `2`.

The install maps the matcher to Antigravity's tools: `run_command`, `write_to_file`, `write_file`, `replace_file_content`, `edit_file`, `multi_replace_file_content` and `notebook_edit`. Hooks run with the plugin folder as their working directory. The agent's directory is `cwd` in the input.

The input is `{"toolCall": {"name": ..., "args": {...}}, "cwd": ...}` with CamelCase arguments. `ratchet hook pre-tool` normalizes it internally:

- `run_command` is `Bash`, with `CommandLine` as the command and its own `Cwd` as the directory.
- `write_to_file` and `write_file` are `Write`.
- `replace_file_content` and `edit_file` are `Edit`.
- `multi_replace_file_content` is `MultiEdit`.
- `notebook_edit` is `NotebookEdit`.
- The file is `TargetFile` (or `Path`).

The answer is Antigravity's:

| Ratchet | Antigravity |
| --- | --- |
| deny | `{"decision": "deny", "reason": ...}` |
| ask | `{"decision": "force_ask", "reason": ...}` |
| no rule fires | `{"decision": "ask"}` |

- **`ask` becomes `force_ask`** because Antigravity's `ask` respects a cached "Always Allow". That would let a later merge, agent-ready label, write of a CI workflow or an agent-instruction file, or a command line the guard cannot read through without the owner.
- **A guard path change on a branch** gets no verdict from the guard, so it meets Antigravity's normal prompt, as any edit does.
- **No rule fires:** the guard answers a plain `ask`, Antigravity's normal prompt, which honours a cached "Always Allow" as it would without the guard.

The session hook answers `SessionStart` with `{"injectSteps": [{"systemMessage": {"systemMessage": ...}}]}`.

`~/.gemini/config/plugins/**`, `~/.gemini/config/hooks.json`, `~/.gemini/config/config.json`, and `~/.ratchet/versions/**` are locked, and `agy plugin uninstall` and `agy plugin disable` are denied.

## Names

| In the skills | Here |
| --- | --- |
| `ratchet` CLI | resolved via `RATCHET_BIN`, `~/.ratchet/bin/<version>/<target>/ratchet`, or `PATH` (`hooks/ratchet-hook.sh --resolve`) |
| `${CLAUDE_SKILL_DIR}` | the skill folder under `~/.gemini/config/plugins/<plugin>/skills/<name>/` |
| `${CLAUDE_PLUGIN_ROOT}` | the plugin folder, `~/.gemini/config/plugins/ratchet` |
| `disable-model-invocation: true` | read the `SKILL.md` and follow it |
| the question tool | ask in plain text |
| `claude plugin list` | `agy plugin list` |

## Verified

Live `agy` sessions across multiple adopted repositories verify:

- `agy plugin install` stages `PreToolUse`, `PostToolUse`, `Stop`, and `SessionStart` hooks and skips `SubagentStart`.
- Guard denials, `force_ask` prompts, and plain `ask` passthrough work live via `hooks/ratchet-hook.sh` and the compiled `ratchet` binary.
- `workflows/pipeline.py` runs `workflows/pipeline.js` through Antigravity's Python workflow runner using the compiled `ratchet` CLI with `## The stance` prepended to every role prompt.
