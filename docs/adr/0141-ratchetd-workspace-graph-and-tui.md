---
status: accepted
---
# `ratchetd` local incremental gate daemon, polyglot workspace graph, and terminal dashboard

Amends ADR 0132.

## Context

Running `ratchet check` previously re-executed every matching gate from scratch on every invocation, even when the working tree was unchanged or when an edit touched only one package in a multi-package polyglot repository. Contributors also lacked a live, zero-dependency terminal view combining gate timing bars, ceiling headroom, daemon cache hit rates, active `quality/owed.toml` items, and recent guard decisions.

## Decision

1. **Add a zero-dependency polyglot workspace dependency graph in `crates/ratchet-core/src/workspace.rs`.**
   - Scan repositories (skipping `.git`, `node_modules`, `.venv`, `target`, `.ratchet`, `dist`, `build`, `__pycache__`, and `venv`) for `Cargo.toml`, `pyproject.toml`, `package.json`, and `go.mod` manifests.
   - Resolve intra-workspace dependency edges across path references and normalized package names, compute deterministic SHA-256 content fingerprints per package and whole-repo tree via `crate::crypto::sha256` with an in-memory `(mtime, size)` stat cache, and expose `affected_packages()` (reverse transitive closure) and `affected_gates()` (selective path-scoped gate invalidation leaving independent sibling packages cached).
2. **Ship the `ratchetd` local incremental gate daemon in `crates/ratchet-core/src/daemon.rs`, `crates/ratchet-cli/src/bin/ratchetd.rs`, and `ratchet daemon`.**
   - Listen on a Unix domain socket (`<repo>/.ratchet/ratchetd.sock`, `$RATCHET_DAEMON_SOCK`, or `--socket`) with a sibling `.pid` file, stale-socket detection on startup, and an RAII drop guard that guarantees clean shutdown with zero stale `.sock` or `.pid` files.
   - Serve a line-delimited JSON protocol (`ping`, `status`, `workspace`, `invalidate`, `check`, `shutdown`), caching gate verdicts in memory and on disk at `.ratchet/daemon-cache.json` keyed by `(gate_name, input_fingerprint, command_hash)`.
   - Stream live stdout/stderr chunks back to clients on cache misses and run a configurable background polling watcher (`--poll-ms`, default 500 ms) that pre-warms Tier-0 and affected Tier-1 gates incrementally when idle.
   - Integrate `ratchet check` to transparently attach to a live `ratchetd` socket (or auto-start with `--daemon` / `RATCHET_DAEMON=1`, bypassed via `--no-daemon`) while falling back cleanly to direct `runner.rs` execution when no daemon is reachable so CI and existing workflows stay deterministic.
3. **Add a pure-std five-panel terminal dashboard in `crates/ratchet-core/src/tui.rs` (`ratchet tui`) plus a stack-neutral Python bridge in `scripts/daemon.py` registered in `scripts/ratchet_run.py`.**
   - Render Live Gate Gantt/Timings, Ceiling Headroom, Cache Hit Rates, Active `owed` Items, and Live Guard Decisions in ANSI, plain-text (`--no-ansi`), single-shot (`--once`), bounded refresh (`--interval-ms`, `--max-frames`), and machine-readable (`--json`) modes.
   - Preserve 100% backward compatibility with all existing Python scripts, hooks, skills, and stack-name neutrality checks.

## Considered options

- **Require external Rust crates (`notify`, `tokio`, `ratatui`, `serde`).** Rejected: violates Ratchet's zero-dependency invariant, expands the supply-chain surface, and bloats the compiled binary.
- **Cache gate results only at the whole-repository tree level.** Rejected: any edit in a monorepo would invalidate unrelated sibling package gates, losing incremental speedups.
- **Make `ratchet check` fail when `ratchetd` is not running.** Rejected: CI environments and ephemeral sandboxes run one-shot checks without background daemons; transparent attach with direct-runner fallback preserves determinism everywhere.

## Refutation criterion

This decision is wrong if:

- a warm `ratchet check` against a running `ratchetd` on an unchanged workspace takes 100 ms or more,
- editing one workspace package invalidates the cached gate of an independent sibling package that does not depend on it,
- stopping `ratchetd` leaves behind a stale `.sock` or `.pid` file,
- `ratchet tui --once` or `--json` omits any of the five required panels,
- any external crate or Python runtime dependency is introduced, or any stack-tool name leaks into shipped Python scripts, or
- Rust workspace line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement/branch coverage drops below 100%.

## Consequences

- Local edit-check loops reuse cached sibling gates and return warm unchanged checks in single-digit to low-double-digit milliseconds while CI retains zero-daemon direct execution.
- Repositories gain both a standalone `ratchetd` binary and integrated `ratchet daemon` / `ratchet tui` commands alongside `scripts/ratchet_run.py daemon` and `scripts/ratchet_run.py tui`.
- The polling watcher avoids platform-specific kernel watch crates at the cost of a small configurable poll interval (default 500 ms).
