# Ratchet in pi

pi installs packages from git. A package is a directory with `extensions/` and `skills/`, or a `package.json` with a `pi` key naming them.

## Install

This repository is a package: its `package.json` points pi at `skills/` and at the guard extension (`adapters/pi/ratchet-guard.ts`).

Ratchet runs standalone with zero required dependencies:

```bash
pi install git:github.com/Simon-GitHub-Code/ratchet
```

Optional companion packages:

```bash
pi install git:github.com/michael-denyer/pstack-claude
pi install git:github.com/mattpocock/skills
pi install git:github.com/pbakaus/impeccable
```

`pi list` shows installed packages. If you install optional `mattpocock/skills` or `impeccable`, configure their skill filters in `~/.pi/agent/settings.json` in your own shell (the guard denies an agent's edit of that file):

- **mattpocock/skills:** narrow the package to the skills its Claude plugin ships (minus `tdd` and `teach` if `pstack` is also installed) so drafts and colliding names do not shadow other skills.
- **impeccable:** add `"skills": ["~/.pi/agent/git/github.com/pbakaus/impeccable/.pi/skills"]`.

pi reads frontmatter with a strict YAML parser. A `description` holding `: ` must be quoted, or the skill is skipped.

## The guard

`adapters/pi/ratchet-guard.ts` is a pi extension calling `hooks/ratchet-hook.sh` (or `$RATCHET_BIN` directly) with `--format pi`:

- **On `tool_call`** it maps pi's `bash`, `edit` and `write` to `Bash`, `Edit` and `Write`, invokes `ratchet hook pre-tool --format pi`, and returns `{ block: true, reason }` on `deny`. On `ask` it uses `ctx.ui.confirm` when the session has a UI, and blocks when it has none.
- **A guard that cannot run** blocks too: fail closed, as in Claude Code.
- **On `before_agent_start`** it runs `ratchet hook session-start --format pi`, rewrites `/ratchet:<name>` slash commands to pi's `/skill:<name>`, and appends the stance to the system prompt.

## Names

| In the skills | Here |
| --- | --- |
| `ratchet` CLI | resolved via `hooks/ratchet-hook.sh --resolve` or `PATH` |
| `${CLAUDE_SKILL_DIR}` | the skill folder inside the installed package under `~/.pi/agent/` |
| `${CLAUDE_PLUGIN_ROOT}` | `~/.pi/agent/git/github.com/Simon-GitHub-Code/ratchet` |
| `disable-model-invocation: true` | honoured: the skill is left out of the model's list and runs only as the owner's `/skill:<name>` |
| the question tool | `ctx.ui.confirm` and `ctx.ui.select` in extensions |
| subagents | pi subagent extensions, or run pipeline roles by hand from `skills/method/pipeline.md` |
| `claude plugin list` | `pi list` |
| `/ratchet:init` | `/skill:init` |

## Verified

- All Ratchet skills load cleanly in pi alongside optional companion packages.
- `adapters/pi/ratchet-guard.ts` parses cleanly (`just parse-adapters`) and blocks `git push --force` while passing benign commands through `ratchet hook pre-tool --format pi`.
