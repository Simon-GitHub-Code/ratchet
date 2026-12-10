---
status: accepted
---
# Unified local-first telemetry, stats, and fleet visibility

Amends ADR 0117 and ADR 0132.

Ratchet repositories already emit repo-local timing records (`.ratchet/timing.jsonl`) and drift/lifecycle rows (`.ratchet/events.tsv`), and the OTLP test sink (`scripts/telemetry_sink.py`) verifies runtime exports during service checks. Across multiple repositories, git worktrees, and developer or CI machines, operators still lacked a unified, zero-egress store and CLI to answer core operational questions: how often agents merge autonomously, how many owner interrupts occur per week, how long branches take to reach green, which guard rules create friction, whether caches and tests are healthy, which slow gates catch zero real defects, and which repositories have pin drift, broken version caches, owed items, or failing gates.

## Decision

1. **Maintain a unified, append-only local-first telemetry store under `~/.ratchet/telemetry/events.jsonl` (`$RATCHET_TELEMETRY_DIR`).**
   - Implement typed `version = 1` JSONL event validation, recording, and ingestion in `crates/ratchet-core/src/telemetry.rs` with zero external dependencies.
   - Support five canonical event kinds: `gate_run`, `bite_run`, `guard_decision`, `merge_verdict`, and `flake_event`.
   - Automatically unify repo-local `.ratchet/timing.jsonl` and `.ratchet/events.tsv` alongside `~/.ratchet/telemetry/events.jsonl` during `ratchet stats` aggregation so existing adopted repositories gain visibility immediately without migration.
   - Compute seven operational metrics in `compute_stats`: `autonomy_rate`, `owner_interrupts_per_week`, `mean_time_to_green_s`, `top_guard_friction`, `cache_hit_ratio`, `flake_rate`, and `per_gate_efficiency` (flagging zero-catch slow gates as `prune_candidate` to lay the foundation for automated gate pruning).
2. **Add a local-first multi-repo and optional SSH fleet scanner (`crates/ratchet-core/src/fleet.rs`).**
   - Scan configured local workspace roots (`--root <dir>` or `~/.ratchet/fleet.toml` `[local].roots`) for adopted repositories and git worktrees, reporting pinned vs installed version drift, missing version cache entries (`~/.ratchet/versions/<pin>`), `quality/owed.toml` counts, recent failed or slow gates from `.ratchet/timing.jsonl`, and active `.ratchet/` lock or session markers.
   - Enforce a strict zero-egress default: make zero network or SSH calls unless the operator explicitly passes `--host <ssh-alias>` or configures `[[host]]` entries in `~/.ratchet/fleet.toml`.
   - Execute remote scans over `ssh -o BatchMode=yes -o ConnectTimeout=5` with strict per-host fault isolation so an unreachable host or malformed remote response records an error entry for that host while all reachable hosts still report cleanly.
3. **Expose native CLI subcommands and a backward-compatible stdlib Python bridge.**
   - Add `ratchet stats` and `ratchet fleet` to `crates/ratchet-cli/src/lib.rs`.
   - Extend `scripts/telemetry_sink.py` with optional unified event recording while preserving 100% backward compatibility with all existing flags, functions, and exit behavior.
   - Add `scripts/fleet.py` (stdlib-only, zero stack-tool names) providing offline parity and delegating to the compiled `ratchet` binary when available, and wire `stats` and `fleet` into `scripts/ratchet_run.py`.

## Refutation criterion

This decision is wrong if:

- `ratchet stats` or `ratchet fleet` performs any network or SSH call when no `--host` argument is passed and no `[[host]]` entry is configured in `fleet.toml`,
- an unreachable or misconfigured SSH host prevents healthy local repositories or other reachable SSH hosts from reporting cleanly in `ratchet fleet` or `scripts/fleet.py fleet`,
- `compute_stats` fails to surface a zero-catch slow gate (`defects_caught == 0` with wall-clock time at or above the prune threshold) as `prune_candidate = true`,
- any existing caller or test of `scripts/telemetry_sink.py` breaks or changes output when unified telemetry recording is not enabled,
- any shipped file under `skills/`, `scripts/`, `hooks/`, or `workflows/` introduces a stack-tool name caught by `just leaks` or `hooks/tests/test_stack_names.py`, or
- Rust workspace line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement or branch coverage drops below 100%.

## Considered options

- **Push telemetry directly to a remote SaaS or hosted collector by default.** Rejected: violates Ratchet's local-first, zero-egress privacy stance and breaks air-gapped or offline workflows.
- **Store telemetry in an embedded SQL database.** Rejected: requires external dependencies or heavy bindings in Rust and prevents simple append-only inspection, diffing, and line-oriented tooling across heterogeneous environments.
- **Fail the entire `ratchet fleet` command when one remote SSH host times out.** Rejected: a single asleep laptop or unreachable build host would blind operators to all local repos and healthy remote hosts; per-host fault isolation keeps fleet status actionable.
