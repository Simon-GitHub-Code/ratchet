# Ratchet in Antigravity

Antigravity's CLI (`agy`) installs a Claude Code plugin from its git URL and converts the plugin's hooks to its own `hooks.json`. Its hook JSON is not Claude Code's, so the guard and the session hook translate (below), and no adapter file is needed.

## Install

```bash
agy plugin install https://github.com/Simon-GitHub-Code/ratchet
agy plugin list
```

`agy plugin list` should show `ratchet` as enabled. The plugin lands in `~/.gemini/config/plugins/ratchet/`, with its hooks in `hooks.json` there.

- Antigravity has no `SubagentStart` event, so the install skips that hook. The feature pipeline (`workflows/pipeline.py`) injects the compact `## The stance` card from `skills/method/SKILL.md` into every spawned role prompt directly.
- Antigravity overwrites `~/.gemini/config/plugins/ratchet/` in place on upgrade. On `SessionStart`, Ratchet snapshots each installed release once into `~/.ratchet/versions/<version>` (locked under the `plugin` guard group), so repositories pinned to earlier releases continue running their pinned tree locally without a Claude Code cache.
- Ratchet runs standalone with zero required dependencies. `/ratchet:init` detects whichever optional companion plugins (`mattpocock-skills`, `pstack`, `impeccable`) are installed, never auto-installs missing ones without asking, and reports installed vs missing optional companions in its hand-over.

## Upgrade

```bash
agy plugin install https://github.com/Simon-GitHub-Code/ratchet
```

`agy plugin` has no separate `update` or `upgrade` subcommand. Running `agy plugin install` again replaces `~/.gemini/config/plugins/ratchet/` in place and regenerates its `hooks.json`.

## The guard

The install maps the matcher to Antigravity's tools: `run_command`, `write_to_file`, `write_file`, `replace_file_content`, `edit_file`, `multi_replace_file_content` and `notebook_edit`. Hooks run with the plugin folder as their working directory. The agent's directory is `cwd` in the input.

The input is `{"toolCall": {"name": ..., "args": {...}}, "cwd": ...}` with CamelCase arguments. `hooks/ratchet_guards/hook.py` turns it into Claude's shape:

- `run_command` is `Bash`, with `CommandLine` as the command and its own `Cwd` as the directory.
- `write_to_file` and `write_file` are `Write`.
- `replace_file_content` and `edit_file` are `Edit`.
- `multi_replace_file_content` is `MultiEdit`.
- `notebook_edit` is `NotebookEdit`.
- The file is `TargetFile`.

The answer is Antigravity's:

| Ratchet | Antigravity |
| --- | --- |
| deny | `{"decision": "deny", "reason": ...}` |
| ask | `{"decision": "force_ask", "reason": ...}` |
| no rule fires | `{"decision": "ask"}` |

- **`ask` becomes `force_ask`** because Antigravity's `ask` respects a cached "Always Allow". That would let a later merge, agent-ready label, write of a CI workflow or an agent-instruction file, or a command line the guard cannot read through without the owner.
- **A guard path change on a branch** gets no verdict from the guard, so it meets Antigravity's normal prompt, as any edit does.
- **No rule fires:** the guard answers a plain `ask`, Antigravity's normal prompt, which honours a cached "Always Allow" as it would without the guard. Antigravity has no answer for "no opinion". A missing or empty `decision` is a deny: under 0.9.0 and 0.9.1 the guard answered `{}` when no rule fired, and agy 1.5.6 refused every command and edit, `git status` included, with `tool call denied by pre-tool hook:` and an empty reason. `allow` would auto-approve past Antigravity's own permission prompt.

The session hook answers `SessionStart` with `{"injectSteps": [{"systemMessage": {"systemMessage": ...}}]}`.

`~/.gemini/config/plugins/**`, `~/.gemini/config/hooks.json`, `~/.gemini/config/config.json` (which enables plugins), and `~/.ratchet/versions/**` are locked, and `agy plugin uninstall` and `agy plugin disable` are denied.

## Names

| In the skills | Here |
| --- | --- |
| `RATCHET_PLUGIN`, the plugin an adopted repository's gates run from | unset: the session hook, once it has run in the repository, records the installed copy's folder in `.git/ratchet-plugin`, and the template `justfile` reads it. Until then, export it as `~/.gemini/config/plugins/ratchet`, the folder the install made |
| `${CLAUDE_SKILL_DIR}` | the skill folder under `~/.gemini/config/plugins/<plugin>/skills/<name>/` |
| `${CLAUDE_PLUGIN_ROOT}` | the plugin folder, `~/.gemini/config/plugins/ratchet`. Hooks run with it as their working directory. Skill commands invoke `scripts/ratchet_run.py` through a fallback chain (`CLAUDE_PLUGIN_ROOT` -> `RATCHET_PLUGIN_DIR` -> `RATCHET_PLUGIN` -> `.git/ratchet-plugin` -> `~/.gemini/config/plugins/ratchet`), so they resolve even when `CLAUDE_PLUGIN_ROOT` is unset |
| `disable-model-invocation: true` | read the `SKILL.md` and follow it |
| the question tool | ask in plain text |
| `claude plugin list` | `agy plugin list` |

## Verified

Live `agy` sessions across multiple adopted repositories verify:

- `agy plugin install` stages `PreToolUse` and `SessionStart` hooks and skips `SubagentStart`.
- Guard denials, `force_ask` prompts, and plain `ask` passthrough work live (`0.9.2+`).
- `workflows/pipeline.py` runs `workflows/pipeline.js` through Antigravity's Python workflow runner with `## The stance` prepended to every role prompt.
- `~/.ratchet/versions/<version>` caches installed releases across in-place `agy` upgrades and resolves pinned releases directly via `$root/$want_ver` in `plugin_choice`.
