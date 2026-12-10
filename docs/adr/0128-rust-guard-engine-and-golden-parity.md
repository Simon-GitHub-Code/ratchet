---
status: accepted
---
# Native Rust guard engine (`ratchet hook`), hardened TypeScript adapters, and 20-case 6-runtime golden parity suite

Amends ADR 0016, ADR 0042, and ADR 0060.

Running Python hooks on every `PreToolUse`, `PostToolUse`, `Stop`, and `SessionStart` event pays repeated interpreter startup overhead plus per-call `git` subprocesses. At the same time, Ratchet now supports six coding-agent runtimes (Claude Code, Antigravity, Codex, Grok, Pi, and OpenCode) whose tool schemas and hook envelopes differ, while existing Python-adopted repositories must stay 100% backward compatible until `v1.0.0`.

## Decision

1. **Implement a zero-dependency native Rust guard engine (`ratchet hook <event> [--format <fmt>]`) in `crates/ratchet-core`, `crates/ratchet-guards`, and `crates/ratchet-cli`.**
   - Add a zero-dependency recursive-descent JSON parser (`crates/ratchet-core/src/json.rs`) and native `.git` reader (`crates/ratchet-core/src/git.rs`) that inspects normal `.git/` directories, linked worktree `.git` pointers + `commondir`, `HEAD`, loose and packed refs, and `<git-common-dir>/.ratchet-manifest-cache.json` directly in Rust without spawning per-call `git` forks on hot paths.
   - Implement the full `PreToolUse`, `PostToolUse`, `Stop`, `SessionStart`, and `SubagentStart` rule engine in `crates/ratchet-guards`: 6-runtime tool normalization (including Antigravity `edit_file(Edits=[...])` and Codex/OpenCode `apply_patch`), `guards/manifest.toml` glob and additive-growth matching, additive `GLOSSARY.md` / `docs/adr/` / `tests/contracts/**` / immutable `tests/ground-truth/**` enforcement, shell/git/gh/harness/writer/inline-interpreter guards, disposable `/tmp` worktree `rm -rf` allowance, `ci-watch` state tracking and stop blocking, and `<20 ms` `SessionStart` mode detection.
   - Ship the Rust engine strictly alongside the existing Python hooks (`hooks/guard.py`, `hooks/ci_watch.py`, `hooks/session.py`, `hooks/hooks.json`) with zero breaking changes to Python-adopted repositories.
2. **Harden Pi and OpenCode TypeScript adapters (`adapters/pi/ratchet-guard.ts`, `adapters/opencode/ratchet-guard.ts`).**
   - Enforce an explicit 10-second subprocess timeout on every guard and session invocation, failing closed (`deny` in Pi, thrown `Error` in OpenCode) if the subprocess times out.
   - Invoke the compiled `ratchet` binary (`ratchet hook <event> --format pi|opencode`) whenever `RATCHET_BIN` is set, falling back cleanly to `python3 -E -s` otherwise.
3. **Enforce a 20-case 6-runtime golden parity suite (`hooks/tests/test_golden_parity.py`) and CI latency budgets.**
   - Encode all 20 canonical guard, additivity, shell/git/gh, inline-script, `ci-watch`, and `SessionStart` cases in one structured corpus and execute them against the Rust `ratchet hook` binary (all 6 runtime formats plus canonical `guard-protocol v2`), the Python hooks, and both TypeScript adapters.
   - Enforce the Rust parity suite and latency budgets (`ratchet hook pre-tool` on `echo hi` < 5 ms median; `ratchet hook session-start` in an adopted repo < 20 ms median over 20 runs) in the `rust` job of `.github/workflows/ci.yml`.

## Refutation criterion

This decision is wrong if:

- any of the 20 golden cases produces a different allow/deny/ask outcome between the Rust `ratchet hook` engine and the Python hooks,
- `ratchet hook pre-tool` on a benign command exceeds 5 ms median or `ratchet hook session-start` exceeds 20 ms median on standard CI runners,
- Rust workspace line coverage drops below 100% or external crate dependencies are introduced into `ratchet-core`, `ratchet-guards`, or `ratchet-cli`,
- Pi or OpenCode adapters fail open when a guard subprocess hangs past its timeout, or
- existing Python-adopted repositories break when `RATCHET_BIN` is unset.

## Considered options

- **Replace `hooks/hooks.json` immediately with `ratchet hook`.** Rejected: existing adopted repositories without a downloaded binary would break on upgrade; shipping Rust alongside Python until `v1.0.0` keeps upgrades non-breaking while proving parity in CI.
- **Depend on external Rust crates (`serde`, `toml`, `git2`, `globset`).** Rejected: external crates inflate binary size, compile time, supply-chain surface, and break Ratchet's zero-dependency standard-library-only invariant.
- **Shell out to `git` on every `ratchet hook` call.** Rejected: spawning `git` on every hook invocation pushes median latency past the 5 ms pre-tool and 20 ms session-start budgets; reading `.git` files and `.ratchet-manifest-cache.json` natively eliminates hot-path forks.
