---
status: accepted
---
# Plugin-agnostic companion extensibility via `~/.ratchet/config.toml` and advisory `ratchet.toml`

Ratchet must stay completely self-contained and vendor-neutral for standalone contributors while letting individuals and teams plug their own worker kickoff preambles and stage-specific companion skills into the isolated-role feature pipeline without editing Ratchet itself or taking a mandatory dependency on any third-party plugin.

Previously, `scripts/companions.py` resolved only a fixed list of legacy optional companion plugins in `scripts/companions.json`, had no user-level or repository-level TOML configuration layer, could not prepend user-chosen worker kickoff instructions (such as a personal or organization `worker.md` file) on line 1 of spawned pipeline subagents, and offered no opt-in discovery snippet for third-party plugins installed on disk.

## Decision

1. **User-level `~/.ratchet/config.toml` and repository advisory `ratchet.toml` in `scripts/companions.py`.**
   - Read optional user configuration from `$RATCHET_USER_CONFIG` (when set) or `~/.ratchet/config.toml`, supporting:
     - `worker_preamble_files`: list of file paths (with `~` expansion); each existing file emits `Read <resolved_path> before anything else.` at the top of the worker preamble, while missing files are skipped gracefully and recorded as advisory warnings for `scripts/doctor.py`.
     - `worker_preamble_lines`: optional inline kickoff lines appended after resolved preamble files.
     - `[companions.roles]`: mapping of pipeline stages (`spec`, `holdout`, `write`, `critic`, `review`, `fix`, `ui`) and legacy role keys from `companions.json` to a skill identifier string or list of strings.
   - Read optional repository-level `ratchet.toml` `[companions]` for advisory stage roles, advisory preamble files/lines, and advisory `playbooks`.
   - Apply deterministic merge precedence: user `~/.ratchet/config.toml` overrides matching role keys and extends unconfigured roles from repository `ratchet.toml`, while user preamble lines precede repository advisory preamble lines. Uninstalled or missing advisory skills and files are skipped silently with zero noise in standalone runs.
   - Expose backward-compatible CLI and JSON outputs (`--preamble`, `--roles`, `--config`, `--discover`, plus `worker_preamble` and `roles` keys alongside existing role mappings in `--json`).
2. **Plugin-agnostic discovery (`discover_plugins` and `--discover`).**
   - Scan standard harness plugin directories (excluding `ratchet`) without hardcoding mandatory third-party vendors, finding any installed plugin's skills and `worker.md` files.
   - Generate a copy-pasteable `~/.ratchet/config.toml` snippet only when installed companion plugins are found; emit nothing when none are installed.
3. **Automatic line-1 worker preamble injection, stage role hooks, and full harness inheritance in `workflows/pipeline.js` and `workflows/pipeline.py`.**
   - Load resolved companion configuration (`worker_preamble`, `role_skills`, and legacy `companions`) from `scripts/companions.py` and preflight output in `workflows/pipeline.js` and `workflows/pipeline.py`.
   - Prepend configured `worker_preamble` on line 1 of every spawned subagent prompt (above Ratchet's own method preamble and stance block in `workflows/pipeline.py`, without duplicating lines).
   - Inject resolved `[companions.roles]` skills into the matching stage prompts (`spec`, `holdout`, `write`, `critic`, `review`, `fix`, `ui`) while preserving Ratchet's merge-safety precedence and zero-reference standalone output when unconfigured.
   - Preserve full harness inheritance on every subagent invocation (never stripping installed plugins, skills, or MCP tools).
4. **Opt-in companion discovery and config status in `scripts/doctor.py`.**
   - Extend `check_companions` to report configured `~/.ratchet/config.toml` / `ratchet.toml` status, flag missing configured `worker_preamble_files` (or malformed TOML / uninstalled user role skills) as advisory warnings, and include the opt-in `--discover` snippet only when unconfigured companion plugins are detected on disk. Standalone runs with zero plugins and no config remain clean and silent.

## Refutation criterion

This decision is wrong if:

- A standalone contributor with zero companion plugins and no config files sees any external plugin reference, warning, or broken skill instruction in `scripts/companions.py`, `scripts/doctor.py`, `workflows/pipeline.js`, or `workflows/pipeline.py`.
- A user-configured `worker_preamble_files` entry fails to appear on line 1 of every subagent prompt spawned by `workflows/pipeline.js` or `workflows/pipeline.py` (including when stance injection is enabled).
- A missing configured `worker_preamble_files` path or an uninstalled repository advisory skill in `ratchet.toml` crashes a pipeline run instead of skipping gracefully.
- Existing adopted repositories or callers of `scripts/companions.py` (`--check`, `--json`, `pipeline_map`) experience breaking contract changes.

## Considered options

- **Hardcode support for additional named third-party plugins in `scripts/companions.json` and `workflows/pipeline.js`.** Rejected: couples Ratchet to specific vendors and still prevents individuals or organizations from attaching private plugins, local skills, or custom `worker.md` preambles.
- **Store user worker preambles inside the repository (`docs/process/binding.md` or `AGENTS.md`).** Rejected: forces personal workflow preferences onto every contributor in a shared repository and triggers guard-path churn; splitting personal `~/.ratchet/config.toml` from advisory `ratchet.toml` keeps personal preferences local while letting teams share optional recommendations safely.
- **Require `scripts/doctor.py` to auto-write `~/.ratchet/config.toml` when plugins are detected.** Rejected: mutating user home config silently violates opt-in extensibility; printing a copy-pasteable snippet only when unconfigured companions are present keeps adoption explicit and reversible.
