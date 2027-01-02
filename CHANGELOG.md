# Changelog

## 1.2.1

Patch release fixing Lean audit false positives and canonical config-digest conformance found while upgrading Morpheus to `1.2.0`.

- **Allow `of_decide_eq_true` in Lean proofs (`crates/ratchet-core/src/formal/lean.rs`).** Stops flagging the standard kernel-checked theorem `of_decide_eq_true` alongside `sorry`, `admit`, and `native_decide`.
- **Scope Lean `:= rfl` checks to theorem declarations (`crates/ratchet-core/src/formal/lean.rs`).** Allows local `have` bindings using `:= rfl` inside multi-step proofs while still rejecting tautological `theorem` and `lemma` declarations (including `private`, `protected`, `noncomputable`, `local`, and `scoped` modifiers).
- **Accept `code_bites` for Lean model witnesses (`crates/ratchet-core/src/formal/audit.rs`).** Stops requiring duplicate `formal/model-bites.toml` entries when a Lean or Aeneas manifest entry already declares `code_bites`.
- **Accept `quality/config-digests.toml` in conformance (`crates/ratchet-core/src/conformance/templates.rs`).** Stops requiring an empty `quality/snapshots/` directory when canonical config digests are committed in `quality/config-digests.toml`.

## 1.2.0

Minor release shipping the R32 architecture, caching, daemon, guard, CI, mutation, formal/DST, and diff-ratchet upgrades alongside the polish hardening pass.

Upgrade from `1.1.2` using the README's Upgrading section (or run `/ratchet:upgrade`). These changes reach the project:

- **Mega-module decomposition and dogfooding (`#692`, PRs `#705` and `#706`).** Adds root `ratchet.toml`, scrubs deleted Python and downstream env references, deduplicates CI workflows, decomposes mega/high-LCOM4 modules across `crates/ratchet-{core,guards,cli}`, and tightens repo-wide complexity ceilings.
- **Unified content-addressed verdict cache (`#694`, PR `#707`).** Unifies `ratchetd` and `gate_cache` on the external `VerdictStore`, adds `--verdict-shadow` contradiction checking, `ratchet cache prune`, and isolates `RATCHET_CACHE_DIR` for tests.
- **Concurrent `ratchetd` daemon (`#693`, PR `#708`).** Adds DAG tier-barrier scheduling, resource-lock serialization, OS file watching, cancelable prewarming, and expanded narrowing while removing an extra ping roundtrip on warm hits.
- **Semantic guards, `restack`, and inline waivers (`#695`, PR `#709`).** Adds monotonic semantic diffs, AST read-only shell sinks, `ratchet restack`, wired `shadow_mode`, inline `ratchet:waive` tags with a 30-day expiry ceiling, and hook fast-path improvements.
- **Context budgets, `ratchet explain`, and DAG failure cards (`#696`, PR `#710`).** Adds `quality/docs-budget.tsv` checks, `ratchet explain`, DAG-collapsed failure cards, and risk-tiered pipeline lanes.
- **Single-source `ratchet.toml` and `ratchet migrate` (`#697`, `#691`, PR `#711`).** Unifies config readers on `ratchet.toml`, adds `ratchet render --check`, canonical config AST digests, and idempotent `ratchet migrate`.
- **Dynamic CI planning and `schedule-gate` (`#698`, PR `#712`).** Adds `ratchet ci plan`, blobless scope gating, `schedule-gate` SHA deduplication, and unmapped test-ceiling enforcement.
- **Hermetic fixture bites and bite verdict caching (`#699`, PR `#713`).** Adds `mode = "fixture"` bites under `quality/bites.d/`, content-addressed bite verdict caching, `--only-changed --base`, and `--verdict-shadow` exit 2 on contradiction.
- **Anti-vacuity, formal honesty audits, and macro-aware reachability (`#700`, PR `#714`).** Adds sleep/silent-catch/discarded-verdict anti-vacuity checks, Lean `rfl` / one-sided Kani / panic-only fuzz audits, serde and macro-aware reachability, and test-isolated `hotspot-complexity`.
- **Try::branch-aware `cov-rust` and semantic mutation catalog (`#701`, PR `#715`).** Adds `ratchet quality cov-rust` (LLVM-cov JSON + LCOV merging, opt-in `io_try_branch_mode`, affected-test `nextest`/`vitest` batching) and `ratchet quality mutants-catalog` with risk-stratified boundary operators and cosmetic/equivalent filtering.
- **Epistemic proof lattice, AST mirror hashes, post-`COMMIT` drops, DST sweeps, `WarmServicePool`, and pack trigger catalog (`#702`, PR `#716`).** Requires `model_bites` for Lean/Aeneas models, adds token-normalized `- Mirror-Hashes:` drift checking, `FaultMode::PostCommitDrop`, edge-cut/clock-travel/concurrency sweeps, zero-`unsafe` `WarmServicePool`, and the 9-class Rust / 4-class language-agnostic trigger catalog in `crates/ratchet-core/src/packs.rs`. Signed manifests under `packs/` remain unchanged until re-signed with the first-party Ed25519 release key.
- **Move-aware `ratchet gate diff-ratchet` (`#703`, PR `#717`).** Adds the 16th built-in gate comparing HEAD analyzer findings on BASE and HEAD in detached scratch worktrees or JSON files, preserving credit across line shifts, git renames, 1-to-N subfolder splits, and unambiguous intra-crate moves while rejecting cross-file credit masking, plus `PostCommitDrop` arming-order and `Content-Length` HTTP reader fixes.
- **Polish hardening, 12th self-bite, and CLI wiring (PR `#719`).** Adds checked `Content-Length` math, HTTP `413 Payload Too Large` cap at 8192 bytes, rolling chunk-boundary trigger scanning in `pipe_tcp`, preserves `- Mirrors:` validation when `- Mirror-Hashes:` is present, adds the `diff-ratchet` self-bite (12/12), and wires `ratchet quality ts-mutants`, `ratchet daemon pool-check`, and `ratchet pack triggers`.

## 1.1.2

Patch release failing closed on unreadable `quality/bites.d` directories and non-UTF-8/unreadable fragments in `ratchet conformance`, reporting the exact fragment path in conformance findings, rejecting `--limit 0` in `ratchet bite`, and aligning `--limit` documentation.

Upgrade from `1.1.1` using the README's Upgrading section (or run `/ratchet:upgrade`). These changes reach the project:

- **Fail closed on unreadable `quality/bites.d` and report exact fragment paths (`crates/ratchet-core/src/conformance.rs`, closes #691).** Replaces silent `.unwrap_or_default()` in `load_parsed_bites` with a structured `LoadedBites` result (`present`, `entries`, `problems`) that surfaces `list_bites_files` and `fs::read_to_string` errors as `bites` findings, and emits each finding's exact fragment path (e.g., `quality/bites.d/99-bad.toml` or `quality/bites.d`) in `ConformanceFinding::path`.
- **Reject `--limit 0` in `ratchet bite` (`crates/ratchet-cli/src/lib.rs`, closes #691).** Returns `ExitCode::Usage` with `ratchet bite: --limit must be at least 1` when `--limit 0` is passed.
- **Align `--limit` docs (`skills/method/tiers.md`, `docs/adr/0069-a-pull-request-proves-the-gates-its-change-could-affect-and-the-merge-proves-them-all.md`, closes #691).** Clarifies that `TIMED OUT` is controlled by `bite-run` in `quality/thresholds.toml` (default 900 seconds) while `--limit <N>` caps the number of bites executed (at least 1).

## 1.1.1

Patch release fixing split `quality/bites.d/*.toml` loading in `ratchet conformance`, adding binary version and identity to the `ratchetd` cache key, documenting `daemon install-service` in CLI help, and enforcing `--limit N` in `ratchet bite`.

Upgrade from `1.1.0` using the README's Upgrading section (or run `/ratchet:upgrade`). These changes reach the project:

- **Load `quality/bites.d/*.toml` in `ratchet conformance` (`crates/ratchet-core/src/{runner,conformance}.rs`, closes #689).** Extracts shared `runner::list_bites_files` and routes both conformance bite validation and incident `bite:` reference checks through `quality/bites.toml` plus lexicographically sorted `quality/bites.d/*.toml`, failing cleanly when neither exists or any fragment is malformed.
- **Binary version and identity in `ratchetd` cache key (`crates/ratchet-core/src/daemon.rs`).** Mixes `CARGO_PKG_VERSION` and the resolved binary identity (`RATCHET_BIN` or `std::env::current_exe()` path, size, and mtime) into the persisted daemon cache key so upgrading `ratchet` automatically invalidates stale cached verdicts.
- **Document `daemon install-service` in help (`crates/ratchet-cli/src/{help,lib}.rs`).** Lists `install-service` in `ratchet daemon --help` and top-level usage, and registers `daemon install-service` so `--help` and `-h` print usage and exit `0`.
- **Enforce `--limit N` in `ratchet bite` (`crates/ratchet-core/src/runner.rs`, `crates/ratchet-cli/src/lib.rs`).** Adds `BiteOptions::limit`, parses `--limit` as `usize`, and truncates scheduled bites to `N` even when `--gate <name>` is specified.

## 1.1.0

Minor release replacing raw line, statement, and file-count cliffs with a native zero-dependency code metrics engine, shipping all six generalized verification classes, hardening hooks across all six coding-agent runtimes, sharing `ratchetd` and `ratchet bite` caches across worktrees under `--git-common-dir`, adding stacked pull-request base diffing, making `ratchet upgrade` fail closed by default, and rotating the first-party Ed25519 pack registry key to `ratchet-first-party-v2`.

Upgrade from `1.0.12` using the README's Upgrading section (or run `/ratchet:upgrade`). These changes reach the project:

- **Zero raw line, statement, or file-count cliffs (`Cargo.toml`, `pyproject.toml`, `crates/ratchet-core/src/{conformance,gates/guard_diff}.rs`, `skills/**`).** Allows `clippy::too_many_lines` at workspace level, deletes all 40+ per-function `#[allow(clippy::too_many_lines)]` attributes across `crates/`, removes Ruff `max-statements = 40` (`PLR0915`), and removes `product_lines`, `product_lines_hard`, `product_files`, `product_files_hard`, and `test_lines` from `ChangeSizeOptions`, conformance checks, and workflow skills. Change escalation in `[ceilings.change]` now keys on `decision_points`, `cognitive_delta`, `halstead_bugs_delta`, and `architecture_parts`, while flagging legacy raw line keys for migration.
- **Native `ratchet quality metrics` engine (`crates/ratchet-core/src/quality_ops/{metrics,lexer}.rs`, `crates/ratchet-cli/src/quality_cmd.rs`).** Adds a zero-dependency analyzer for Rust, TypeScript, JavaScript, Python, and Go that measures Cyclomatic complexity, Cognitive complexity, Halstead Volume, Difficulty, Effort, and Delivered Bug Estimate (`V / 3000`), module cohesion (`LCOM4`), Efferent coupling (`Ce` fan-out), nesting depth, parameter count, and Hotspot complexity (`ratchet quality hotspot-complexity`). Automatically strips Rust `#[cfg(test)]` blocks and exempts declared `## Test paths` from product ceilings, and runs in Ratchet's own `just tier0` and all four signed stack packs.
- **Six generalized verification classes (`crates/ratchet-core/src/quality_ops/{rustdoc_checks,hazards,boundary_checks,amplification_eval,diff_cov,mutants_ext,antitautology_ext}.rs`, `crates/ratchet-cli/src/quality_cmd.rs`).** Ships `ratchet quality reachability` and `ratchet quality rust-encapsulation` over parallel cone-cached `rustdoc` JSON (checking non-test entry reachability and forbidding `pub` fields or raw `#[derive(Deserialize)]` on `try_new` / `parse` types), `ratchet quality hazards` (STPA `UCA-*` links to live AST symbols, boundary tests, and `quality/bites*.toml`), `ratchet quality rust-purity` (`wasm32-unknown-unknown` builds), `ratchet quality crate-disjoint`, `ratchet quality kernel-anchors`, `ratchet quality clean-room-oracle`, `ratchet quality query-amplification` (constant-bound `Q(10N)` vs `Q(N)` checks), and `ratchet quality eval-falsify` (`noop == 0.0`, `oracle == 1.0`, output SHA-256 parity, and `T(10N)/T(N)` scaling). Also upgrades `changed-tests` to use Cargo `WorkspaceGraph` reverse-dependency cones (fixing `"mod"` substring matches), adds hunk-scoped `diff-coverage` and `mutate-hunks` / `mutation-plan`, honors `lifecycle = "draft"` and additive routes in `check-wire-compat`, pairs `-` and `+` hunks in `test-tamper`, and catches silent `let ... else { return; }`, unguarded `if let`, and bare `.is_err()` in `anti-tautology`.
- **Four-prover formal verification and target-repo DST (`crates/ratchet-core/src/{formal,formal_deep,dst}.rs`, `crates/ratchet-cli/src/{formal_deep_cli,lib}.rs`).** Adds subprocess drivers and optional SHA-256-verified resolution for `tla-rs`, `lean`, `charon` plus `aeneas`, and `cargo kani`. Encodes the five-valued `Proof` verdict lattice (`Proved`, `Bounded`, `Sampled`, `Violated`, `Unknown`) so `NoTrials`, `AllRejected`, `EmptyProperties`, and `MaxStates` fail closed when `Proved` is required. Adds Tier 0 `ratchet formal audit` (git ancestry between `- Synced:` and `- Mirrors:`, `formal/manifest.toml` parity, orphan file refusal, nested `/- ... -/` comment stripping banning `sorry`/`admit`/`axiom`/`native_decide`, `*_non_vacuous_witness`, `kani::cover!`, production-caller checks for `aeneas_source`, and `formal/model-bites.toml` validation), upgrades `ratchet formal check` with `min_states`/`min_depth`, dynamic `NotHazard` reachability, dual-seed trace diversity, Lean `#print axioms` allowlists, and `--git-common-dir` caching, and replaces hardcoded DST demos with target-repo `ratchet formal dst` supporting 64-bit Groce `SwarmMask`, `ReachTracker` (`Always`, `Sometimes`, `Reachable`), and `rt1_` replay tokens.
- **Six-runtime guard hardening and tail-read locking (`crates/ratchet-guards/`, `hooks/{hooks.json,ratchet-hook.sh}`, `adapters/{opencode,pi}/ratchet-guard.ts`).** Closes bypasses across Antigravity `manage_task` `send_input`, Codex unified-diff and move-plus-update `apply_patch`, Grok `hashline_edit`, OpenCode `multiedit`/`patch`/`apply_patch` and `PostToolUse`/`Stop`, pi `edits` arrays and `Stop`, and home-directory locks (`~/.config/opencode/ratchet/**`, `~/.pi/agent/git/**`). Returns `Decision::Deny` on unclosed shell quotes, fixes `"."` empty-prefix matching in `manifest.rs`, distinguishes read arguments from write targets in `bash.rs` and `locator.rs`, inspects real `git apply` patch paths and `git checkout`/`git restore` targets, removes `diff-coverage-changed` from `ALWAYS_SHARDED_RECIPES`, serializes `events.rs` and `ci_watch.rs` with advisory file locks and tail reads, and bounds `hooks/ratchet-hook.sh` download timeouts under 8 seconds behind a lockfile.
- **Shared `--git-common-dir` `ratchetd`, persistent bite slots, and stacked-PR base diffing (`crates/ratchet-core/src/{workspace,daemon,runner,ci_ops,pipeline/gate_cache,telemetry}.rs`, `crates/ratchet-cli/src/{daemon_cli,ci_cmd,lib}.rs`).** Scopes root `"."` `package.json` ownership to JS and web paths, shares `ratchetd` and `gate_cache` state under `--git-common-dir` with length-framed SHA-256 keys, runs independent daemon gates concurrently, adds dirty-file `rustfmt`/`biome`/`gitleaks` batching and `ratchet daemon install-service`, reuses persistent `<git-common-dir>/ratchet-bite-slots/slot-{N}` worktrees in `ratchet bite`, loads `quality/bites.d/*.toml`, adds `json_pointer` and `regex_replace` faults, rejects generic `expect` patterns shorter than 6 characters or matching `"FAIL"` / `"ERROR"` by default, diffs stacked pull requests against `--base` or `GITHUB_BASE_REF` in `ratchet ci changed` and `ci_ops.rs` while requiring a green default-branch check in `merge-ready`, scopes `ci report` tree hashes to declared paths, and clamps `min_mutants_per_shard`.
- **Conformance alignment, fail-closed `ratchet upgrade`, and `ratchet-first-party-v2` pack rotation (`crates/ratchet-core/src/{conformance,triggers,upgrade,packs,adopt,gates/ops,gates/markers}.rs`, `packs/**`).** Aligns `conformance` with `## Life event signs` and `Rule = kept`, stops treating a bare `Dockerfile` as `life:deployed`, fails closed on unbound `code:outbound-call`, keeps `rolls back safely` gated on `life:deployed and code:stored-format` in `draft` lifecycle, adds rename-aware multiset diffing in `gates/ops.rs`, enforces 30-day `expires: YYYY-MM-DD (#issue)` markers in `gates/markers.rs`, flags unguarded allowlist files, and makes `ratchet upgrade` fail closed by default without auto-grandfathering into `quality/owed.toml` (opt-in `--record-owed` still refuses fail-closed verification findings). Rotates the Ed25519 pack registry key to `ratchet-first-party-v2` and upgrades `rust-cargo`, `ts-pnpm`, `python-uv`, and `go` packs to `1.1.0` with shared `clippy --all-targets`, `cargo deny check advisories`, locked allowlists in `guards/manifest.toml`, `--profraw-only`, `mold`/`lld` + `debug = 0`, and wired `ratchet quality metrics` and `anti-tautology`.

## 1.0.12

Patch release isolating per-slot `CARGO_TARGET_DIR` with post-bite workspace artifact scrubbing in `ratchet bite`, enforcing ADR 0113 locally via `[ratchet:ci-sharded-local]`, fixing heredoc/quote/comment scanning inside `$(...)`, aging out stale `ratchet fleet` gate failures, and adding stale lock reaping to `ratchet doctor`.

Upgrade from `1.0.11` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Per-slot `CARGO_TARGET_DIR` isolation and post-bite workspace artifact scrubbing (`crates/ratchet-core/src/runner.rs`).** Assigns each `ratchet bite` worker slot its own `<base_target>/.ratchet-bite/slot-<slot>` directory and unconditionally exports `CARGO_TARGET_DIR` so mutated Rust bite binaries and `.fingerprint` timestamps never poison the host `target/` directory or cross-contaminate parallel workers. Scrubs mutated workspace crate `.fingerprint/*-<hash>` and `deps/*-<hash>*` entries after every bite while preserving cached third-party crate artifacts, falling back to full workspace-crate invalidation on `Patch` faults or `Cargo.toml`/`Cargo.lock`/`build.rs`/`.cargo` edits.
- **ADR 0113 `[ratchet:ci-sharded-local]` PreToolUse guard (`crates/ratchet-guards/src/{bash,locator,rules,session}.rs`, `skills/method/working.md`).** Denies broad unsharded local runs of CI-sharded heavy gates (`just check`, `just check-deep`, `just bite`, `just bite-all`, `just mutation`, `just mutation-changed` without a single target, `just test-stability*`, `just e2e`, `just coverage`, `just diff-coverage-changed`, recipes listed in `tier1_sharded`/`tier2_sharded`, broad `ratchet bite`, and broad `cargo mutants`) in forge-backed repositories that define `check-push` (unless `CI` or `RATCHET_BITING` is set), while allowing `just check-push`, inspection flags, `just bite-one`, single-target `mutation-changed`, and single-file `cargo mutants -f <path>`.
- **Quote, comment, and heredoc tracking in `scan_command_sub` (`crates/ratchet-guards/src/shell.rs`).** Tracks single quotes, double quotes (with escapes and nested substitutions), word-start `#` comments, and heredocs (`<<EOF`, `<<'EOF'`, `<<"EOF"`, `<<\EOF`, `<<-EOF`) inside `$(...)` so unbalanced parentheses inside quoted strings or heredoc bodies (such as SQL range literals) no longer trigger false `[ratchet:unreadable]` prompts while unclosed substitutions and dangerous nested commands remain caught.
- **24-hour recency window in `ratchet fleet` and stale lock reaping in `ratchet doctor` (`crates/ratchet-core/src/{fleet,runner}.rs`, `crates/ratchet-cli/src/{lib,help}.rs`).** Ages out `timing.jsonl`/`telemetry.jsonl` gate entries more than 24 hours older than the repository's newest recorded timestamp from `recent_failed_gates` and `recent_slow_gates` (preserving `ts == 0` synthetic entries), reports stale 0-byte or dead-PID `.ratchet/reports/*.lock` and `.ratchet/ratchetd.pid` files in `ratchet doctor`, and removes them with `ratchet doctor --repair-locks`.

## 1.0.11

Patch release fixing false-positive bash-guard denials on Python `str.replace(...)` and static `subprocess`/`os.system`/`os.popen` calls, fixing parenthesized `and`/`or` trigger validation in `ratchet conformance`, and stabilizing two CI test races.

Upgrade from `1.0.10` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Distinguish `Path.replace(target)` from `str.replace(old, new)` and format repo-root paths as `.` (`crates/ratchet-guards/src/bash.rs`).** Replaces the bare `".replace("` substring match in `inline_script_mutates` with `has_python_path_replace`, which scans balanced parentheses/brackets/braces and quoted strings (including triple-quoted strings and escapes) and marks `.replace(` destructive only when called with a single argument. Formats empty repo-root `hit.path` values as `"."` in `emit_write_verdicts` so diagnostics read `python3 . (manifest-file)` instead of a double space.
- **Avoid blanket write-denies on cleanly parsed static Python spawns (`crates/ratchet-guards/src/bash.rs`).** Adds `has_opaque_spawn` to `EmbeddedCommands`, supports Python triple-quoted strings (`'''...'''` / `"""..."""`), and removes unconditional `"subprocess"` / `"os.system"` / `"os.popen"` write triggers from `inline_script_mutates`. Static string-list `subprocess.*` calls and plain string-literal `os.system` / `os.popen` / `subprocess.*` calls are verified directly via `check_words` / `check_script_with_state`, while opaque spawns (`os.exec*`, `os.spawn*`, variables, tuples, f-strings, concatenation, non-literal list elements, or unrecognized spawn mentions) remain fail-closed.
- **Handle parenthesized `and`/`or`/`not` expressions in `ratchet conformance` trigger checks (`crates/ratchet-core/src/conformance.rs`).** Splits `later_trigger` expressions on whitespace and parentheses in `check_trigger_kinds_consistency` so expressions such as `code:scheduled-work or (code:concurrency and code:outbound-call)` validate every `code:<kind>` token and still report undeclared kinds inside parentheses.
- **Stabilize daemon prewarm coverage and graceful-stop test timing (`crates/ratchet-core/src/{daemon,ci_ops}.rs`).** Moves `thread::sleep(Duration::from_millis(20))` to the start of the `daemon.rs` prewarm polling loop so the line executes deterministically on iteration 0, and eliminates atomic-marker, shutdown-exit, and server-boot timing races in `with_service_graceful_held_request_protocol`.

## 1.0.10

Patch release fixing false `[ratchet:unreadable]` bash-guard prompts on inline Python scripts containing bracket indexing, escaped quotes, or apostrophes inside `subprocess` argv lists.

Upgrade from `1.0.9` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Split argv-list and shell-string extraction for inline Python (`crates/ratchet-guards/src/bash.rs`).** `extract_embedded_commands` now returns separate argv lists (`Vec<Vec<String>>`) and shell-string commands (`Vec<String>`). Bracket lists `[...]` are scanned only when the Python snippet references a process-spawning API (`subprocess`, `os.exec`, `os.spawn`, `Popen`, `check_call`, `check_output`, `run(`) and are checked directly via `check_words` instead of being joined into a string and re-parsed by the shell lexer. Direct shell-string calls (`os.system`, `os.popen`, `subprocess.*`) skip string literals nested inside `[...]` list arguments, and `extract_string_literals_filtered` skips backslash-escaped characters outside string literals so escaped quotes such as `r[\"databaseId\"]` do not create unmatched quotes. Dangerous `subprocess.run(["git", ...])`, variable-held argv lists (`cmd = [...]; subprocess.run(cmd)`), `os.system(...)`, and `subprocess.run(["bash", "-c", ...])` remain denied.

## 1.0.9

Patch release adding top-level `setup = [...]` support and materialized `*.dist-info` metadata for `ratchet bite`, raising the `ratchet ci report` lock wait timeout to 900 seconds, and excluding plugin install caches from `ratchet fleet` discovery.

Upgrade from `1.0.8` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Top-level `setup = [...]`, materialized `*.dist-info`, and actionable `[MISS]` output in `ratchet bite` (`crates/ratchet-core/src/runner.rs`).** Parses and validates optional top-level `setup = [...]` commands in `quality/bites.toml` and runs them inside each clean bite sandbox before planting faults, failing with the failing command, exit code, and trimmed output tail on error. Materializes every `*.dist-info` directory as a real directory in isolated virtualenvs (still symlinking package code and rewriting `direct_url.json` when present) so `uv` recognizes installed packages without reinstalling dependencies. Appends the last 5 non-empty lines of actual combined output (trimmed and clipped) to `output missing expected diagnostic` misses.
- **900-second default lock wait timeout in `ratchet ci report` (`crates/ratchet-core/src/ci_ops.rs`).** Raises the default shared report lock wait timeout from 300s to 900s so cold-worktree builds do not time out parallel readers while the producer PID is still alive.
- **Plugin install cache exclusion in `ratchet fleet` (`crates/ratchet-core/src/fleet.rs`).** Skips `.grok`, `.claude`, `.gemini`, `.codex`, `.ratchet`, `installed-plugins`, and `plugins/cache` directories during repository discovery so installed plugin copies are not reported as user repositories.

## 1.0.8

Patch release restoring full `v0.29.0` parity across Rust guards, `merge-ready`, `conformance`, `status`, `bite` sandboxes, `gate-cache`, triggers, gates, `merge`, `drain`, and pipeline commands across pull requests #673, #674, and #675.

Upgrade from `1.0.7` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Guard parity across shell, symlink, git, `gh`, and session hooks (`crates/ratchet-guards/`, #673).** Enforces fail-closed `merge_base_file` and `lands_now`, dangling symlink resolution, `$HOME`/`$VAR`/glob expansion, a real shell parser covering heredocs, herestrings, subshells, pipes, `eval`, and `find -exec`, missing `git`/`gh`/plugin-removal rules, fixed false denies on `git reset HEAD` and feature-branch hard resets, hash-chained `.git/ratchet-guard-events.jsonl`, and glossary/ticket/session parity.
- **`merge-ready`, `conformance`, `status`, `bite` sandbox, and `gate_cache` parity (`crates/ratchet-core/src/{runner,conformance,pipeline/gate_cache}.rs`, `crates/ratchet-cli/src/lib.rs`, #674).** Restores full `merge-ready` verdict, tree, door, dispute, ceiling, stakes, and additive-guard checks, full `conformance` checks, `status` `[[owed]]` / `--root` / binding-only repository support, `bite` child env unsetting (`SHARD`, `SHARDS`, `VIRTUAL_ENV`, `RATCHET_RUN`) with `.pth`/`.egg-link`/`direct_url.json` sandbox path rewriting, and `gate_cache` `ExecutableFileBusy` retry.
- **Triggers, gates, `merge`, `drain`, `publish-check`, `ci with-service`, `quality`, and pipeline parity (`crates/ratchet-core/src/{triggers,gates,ci_ops,quality_ops,pipeline}/`, `crates/ratchet-cli/src/`, #675).** Restores `triggers` ADR 0028 exit codes and `--base`/`--count`, `suppressions` tracked-file `never` scan and no-section handling, `markers` dropping `NOTE`, `change-size` ADR 0124 / pre-deployed / `--set`, `guard-diff --fail-unless-additive`, `comments --record`, `ci with-service --loopback-only` `/proc` listener audit, `quality universe --json` arrays and `test-stability --suite`, real `merge --deep`/`<branch>`/`--records`, real `drain` queue/rebase/patch tracking, fail-closed `publish-check`, `feature-preflight`, real exit codes in `timed`, `documents cited`/`expire`, `expect-outputs` regex matching, and `companions --roles` installed filtering.

## 1.0.7

Patch release fixing the final three `ratchet bite` sandbox isolation and `remove` pruning defects exposed by live `morpheus` and `engram` CI runs.

Upgrade from `1.0.6` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Isolated `node_modules/.bin`, `.pnpm` metadata, and root dotfiles plus `npm_config_verify_deps_before_run=false` (`crates/ratchet-core/src/runner.rs`).** Builds real `sandbox/node_modules/.bin` and `sandbox/node_modules/.pnpm` directories (recreating `.bin` symlinks and copying shims, copying regular root dotfiles such as `.modules.yaml`, `.pnpm-workspace-state-v1.json`, and `.ratchet-lock.sha256`, copying `.pnpm` metadata files like `lock.yaml`, isolating `.pnpm/node_modules`, and symlinking `.pnpm` package stores) and exports `npm_config_verify_deps_before_run=false` so pnpm never relinks or mutates the host `node_modules`.
- **Per-sandbox `.venv` / `venv` isolation with rewritten script shebangs (`crates/ratchet-core/src/runner.rs`).** Replaces the direct `sandbox/.venv -> root/.venv` symlink with a real per-sandbox `.venv` tree that copies top-level files (`pyvenv.cfg`, `.lock`), recreates `bin/` symlinks while copying regular scripts with `#!` shebangs rewritten to the sandbox `.venv`, preserves relative `lib64 -> lib` symlinks, and builds real `lib/python*/site-packages` directories with copied `.pth`/`.egg-link` files and editable `*.dist-info` metadata while symlinking third-party package directories so concurrent `uv run` / `uv sync` workers never corrupt host or sibling virtualenvs.
- **Preserved static directory prefixes in `BiteFault::Remove` (`crates/ratchet-core/src/runner.rs`).** Stops empty-parent pruning at each remove pattern's static directory prefix (such as `tests/oracle` for `tests/oracle/**`, `src/engram` for `src/engram/**`, and `tests/a` for `tests/a/b.py`) so targeted suites become empty directories instead of missing paths.

## 1.0.6

Patch release fixing five `ratchet bite` and `ratchet ci with-service` parity defects exposed by live CI runs on `engram` and `morpheus`.

Upgrade from `1.0.5` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Glob expansion and non-empty match check for `remove` bites (`crates/ratchet-core/src/runner.rs`).** Expands `BiteFault::Remove` patterns recursively across the sandbox (skipping `.git`, `node_modules`, `.venv`, `venv`, and `target`), removes matched files, prunes emptied parent directories, and fails with `no file matches <patterns>` when zero files match.
- **`stage`, `commit`, and `alone` options on `[[bite]]` entries (`crates/ratchet-core/src/runner.rs`).** Parses `stage = true`, `commit = true` (rejecting both set together), and `alone = true` in `quality/bites.toml`, staging or committing planted faults in the sandbox git repo before invoking the gate.
- **Preserved git history and isolated `node_modules` in bite sandboxes (`crates/ratchet-core/src/runner.rs`).** Clones repositories with `git clone --shared --no-hardlinks` to keep multi-commit history (overlaying uncommitted working-tree files and falling back to `git init` on unborn HEAD), excludes `node_modules`, `.venv`, `venv`, and `target` in `.git/info/exclude`, and builds a real `sandbox/node_modules` directory (and `@scope` subdirectories) populated with per-entry symlinks so sandbox package mutations never modify the host `node_modules`.
- **Tier 0/1 scoping on `ratchet bite --changed` and parallel `--jobs` execution (`crates/ratchet-core/src/runner.rs`, `crates/ratchet-cli/src/lib.rs`).** Excludes Tier 2 bites from `bite --changed` when no explicit `--gate` is passed, wires `--jobs <n>` (`>= 1`) into `BiteOptions`, runs non-`alone` bites across a `std::thread::scope` worker pool, and runs `alone` bites sequentially while returning outcomes in deterministic order.
- **`with-service --graceful` non-zero exit wording (`crates/ratchet-core/src/ci_ops.rs`).** Reports `the service exited with code <N> (not 0) after SIGTERM` so `graceful-stop` bites expecting `not 0` match.

## 1.0.5

Patch release fixing three rollout defects discovered while upgrading `morpheus` and `engram` to `v1.0.4`.

Upgrade from `1.0.4` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Version-checked `PATH` resolution in `hooks/ratchet-hook.sh`.** Compares a `PATH`-discovered `ratchet` binary's `--version` against `.claude-plugin/plugin.json` before accepting it, fetching the matching SHA-256 verified release into `~/.ratchet/bin/<version>/<target>/ratchet` when the `PATH` binary is stale while preserving offline fallback to the `PATH` binary when `RATCHET_OFFLINE=1` or downloads fail.
- **`justfile` `+` string concatenation and variable expansion in `ratchet conformance` (`crates/ratchet-core/src/conformance.rs`).** Expands quoted segments and variable references across `+` concatenations (such as `tier0_gates := tier0_tree_gates + " secrets-staged markers-staged"`) with depth-bounded cycle protection instead of emitting variable names, `+`, or quotes as missing gates.
- **Matching plugin commit lookup and stale `tree` eviction in `ratchet upgrade` (`crates/ratchet-core/src/upgrade.rs`).** Resolves the installed plugin directory's commit when `--ref` is omitted and its `plugin.json` version matches the target version (falling back to the old ref only when no matching plugin commit is available), and drops any stale `tree` SHA instead of pairing an old tree with a new commit when no tree can be computed.
- **Harness-aware upgrade instructions (`README.md`).** Documents Antigravity (`agy plugin install`) and Claude Code plugin updates alongside refreshing `~/.local/bin/ratchet` via `hooks/ratchet-hook.sh --resolve`.

## 1.0.4

Patch release fixing live fleet reliability, guard, daemon, migration, telemetry, and `ratchet bite` defects surfaced across `factory-new` and `factory-old` `v1.0.x` repositories.

Upgrade from `1.0.3` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Guard protection for the cached binary directory (`crates/ratchet-guards/src/manifest.rs`).** Adds `~/.ratchet/bin` and `~/.ratchet/bin/**` to `PLUGIN_HOME_PATTERNS` so `PreToolUse` denies writes to the executable cache that `hooks/ratchet-hook.sh` runs before `PATH`.
- **Race-free stale and legacy report lock recovery (`crates/ratchet-core/src/ci_ops.rs`).** Acquires report locks atomically via `hard_link` and reclaims 0-byte legacy `flock` files and dead-PID locks inside a `.reclaim` critical section instead of spinning for 300 seconds. Also records stamped timing entries for `alone()` CI jobs when `--report` is set.
- **Sound `justfile` migration and anti-tautology audits (`crates/ratchet-core/src/{migrate,runner,conformance}.rs`).** Emits `just <recipe>` when a recipe uses a shebang, heredoc, line continuation, or multiline shell control flow so `ratchet migrate` never produces bash comment no-ops. `ratchet audit` errors on `#`-prefixed gate commands, excludes built-in plugin gates from missing-bite warnings, and warns on test-only mutations and generic `expect = "FAIL"` bites. `ratchet conformance` cross-checks `ratchet.toml` against `justfile` tier gates and `[architecture]` path globs.
- **Idle-clean `ratchetd`, sound cache invalidation, and stale PID cleanup (`crates/ratchet-core/src/{daemon,workspace}.rs`, `crates/ratchet-cli/src/daemon_cli.rs`).** Replaces the 200 Hz non-blocking accept loop with blocking `accept()`, adds `.gitignore`-aware single-pass workspace scanning with adaptive idle backoff and post-prewarm snapshotting, hashes `justfile` and `ratchet.toml` into gate cache keys, emits telemetry and `prewarm_failures` counts for daemon runs, and removes stale `ratchetd.pid` on `ratchet daemon stop`.
- **Unified fleet health, `doctor`, telemetry, and `plugin-pin` (`crates/ratchet-core/src/{fleet,tui,telemetry,runner}.rs`, `crates/ratchet-cli/src/{lib,help,pipeline_cmd}.rs`).** Recognizes `~/.ratchet/bin/<ver>` and `pinned == installed` in `ratchet fleet`, ignores live `ratchetd.pid` while flagging stale daemon and report locks, stamps `"at"`, `"run"`, and `"tree"` onto `.ratchet/timing.jsonl` and `.ratchet/bite-timing.jsonl`, wires `--root`, `--repair-pins`, and cross-repo safe `--prune-pins` in `ratchet doctor`, honors `--report` on direct `ratchet check`, merges `.ratchet/telemetry.jsonl` into `fleet` and `tui`, and stops `plugin-pin` from falling back to `cwd`.
- **Hardened `ratchet bite` sandbox and `--changed` selection (`crates/ratchet-core/src/runner.rs`).** Supports `args` and `reads` on `[[bite]]` entries, exports `RATCHET_BITING=1` and `CARGO_TARGET_DIR`, skips sockets/FIFOs and symlinks `node_modules`/`.venv` into an initialized git sandbox, and narrows `ratchet bite --changed` to bites affected by changed files.
- **Extended `ratchet ci gate-cache` and trigger re-evaluation (`crates/ratchet-core/src/{pipeline/gate_cache,triggers,runner}.rs`, `crates/ratchet-cli/src/ci_cmd.rs`).** Adds `--tool`, `--required-output`, `--write-ok`, and `@rust-workspace`/`@ts-check` input macros to `ci gate-cache`, re-surfaces `declined` `life:deployed` events when deploy files change after the decline date, fires `code:user-interface` when a UI file and E2E suite coexist, and reports un-ratcheted coverage headroom in `ratchet status`.

## 1.0.3

Patch release eliminating the TCP listen-backlog `ECONNRESET` race during `ratchet ci with-service --graceful` + `ratchet quality load-smoke --until-stopped`.

Upgrade from `1.0.2` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Zero-flake backlog drain before `SIGTERM` on the held-request path (`crates/ratchet-core/src/ci_ops.rs`).** When `with-service --graceful` holds an accepted body-bearing request across `SIGTERM`, it now writes `RATCHET_STOPPING` and lets the load-smoke workers drain their active requests and exit before delivering `SIGTERM` to the service — eliminating unaccepted kernel TCP listen-backlog `ECONNRESET` false positives while keeping the held body request guaranteed in-flight across `SIGTERM`.

## 1.0.2

Patch release completing the mid-flight graceful-shutdown handshake between `ratchet ci with-service --graceful` and `ratchet quality load-smoke --until-stopped` surfaced during live Morpheus `v1.0.1` CI verification.

Upgrade from `1.0.1` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Mid-flight graceful-shutdown protocol in `ratchet ci with-service --graceful` (`crates/ratchet-cli/src/{ci_cmd,help}.rs`, `crates/ratchet-core/src/ci_ops.rs`).** Adds `--signal-after <secs>` (default `1.0`), exports `RATCHET_STOPPING`, `RATCHET_SENDING`, and `RATCHET_HOLD_WITHIN` to the wrapped command, holds a body-bearing target request across `SIGTERM` by withholding its final byte until after the signal is delivered, verifies the service answers the held request and exits `0` within `--graceful`, and fails red when the command never starts sending or the service drops the held request.
- **Full `--until-stopped` lifecycle and JSON body `Content-Type` in `ratchet quality load-smoke` (`crates/ratchet-cli/src/quality_cmd.rs`, `crates/ratchet-core/src/quality_ops.rs`).** Announces targets to `RATCHET_SENDING`, waits for the gate's hold release, sends `Content-Type: application/json` on body-bearing probes, exits workers cleanly on post-stop `ConnectionRefused` or late connection close once `RATCHET_STOPPING` appears, and keeps early pre-stop drops red.

## 1.0.1

Patch release fixing CLI and conformance parity gaps surfaced during live `v1.0.0` fleet dry-runs against adopted repositories (`morpheus` and `engram`).

Upgrade from `1.0.0` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Pure-CLI workflow, timeout, and shipped-gate recognition (`crates/ratchet-core/src/{conformance,triggers}.rs`).** Accepts `ci jobs`, `merge-ready`, `ci forge-runs`, and `ratchet timed` / ` timed ` in custom workflows and justfiles alongside legacy script names, and recognizes pure-CLI `` `ratchet ...` `` commands in `BindingGateRow::is_shipped()` so `conformance` and `audit` do not emit false missing-bite findings.
- **Parallel-recipe runner mode in `ratchet check` (`crates/ratchet-cli/src/{lib,help}.rs`, `crates/ratchet-core/src/runner.rs`).** Adds `--runner`, `--report`, `--jobs`, `--alone`, `--wide`, `--budget`, `--partial`, repeatable/multi-arg `--first` and `--serial`, `--fail-fast`, and `-- <recipes...>` while preserving `ratchet.toml` gate-runner mode unchanged.
- **Graceful shutdown and listener verification in `ratchet ci with-service` (`crates/ratchet-cli/src/{ci_cmd,help}.rs`, `crates/ratchet-core/src/ci_ops.rs`).** Implements `--graceful <secs>` (SIGTERM to the process group, requiring clean exit 0 within budget) and `--listens <spec>` (validating declared listener addresses and ports).
- **Plugin pin resolution and commit/tag matching (`crates/ratchet-cli/src/pipeline_cmd.rs`, `crates/ratchet-core/src/pipeline/records.rs`).** Resolves `--plugin` automatically via `RATCHET_PLUGIN`, `RATCHET_PLUGIN_ROOT`, `<git-common-dir>/ratchet-plugin`, or `cwd`, and accepts a commit match against either `.claude-plugin/commit` or `git rev-parse HEAD`.
- **Full lister stdin, `## Comments` `--files`, and positional paths in `ratchet gate comments` (`crates/ratchet-cli/src/gate_cmd.rs`, `crates/ratchet-core/src/gates/prose.rs`).** Filters `--files` by `docs/process/binding.md` `## Comments` `listed` rows with NUL-terminated output, accepts positional file arguments, and evaluates piped lister records (`path\tline\tkind\ttext`) including `doc` comments outside the published interface and `--changed` diff filtering.
- **Suite execution in `ratchet quality changed-tests` and multi-arg `--only` in `mutation-survivors` (`crates/ratchet-cli/src/{quality_cmd,help}.rs`, `crates/ratchet-core/src/quality_ops.rs`).** Accepts positional suite names (`main`, `e2e`, `all`, etc.), executes each selected suite's `Run files` command from `docs/process/binding.md`, and supports multi-argument `--only <file1> [<file2> ...]` in `mutation-survivors`.
- **Upgrade `owed.toml` and `tree` pin fidelity (`crates/ratchet-core/src/{owed,upgrade}.rs`).** Excludes `"triggers"` alongside `"comments"` in `owed::is_gate_rule` so `conformance` never reports false stale findings on owed trigger entries, and preserves or computes `tree <40-hex>` on `- Ratchet plugin:` during `ratchet upgrade --apply`.

## 1.0.0

Ratchet `1.0.0` completes the transition to a single compiled, zero-dependency Rust CLI (`ratchet`) and incremental daemon (`ratchetd`), retiring all legacy Python runtime hooks and gate scripts. Every guard event, built-in gate, conformance check, upgrade pass, release check, and CI orchestration command now runs natively from the compiled binary with 100% Rust line coverage and zero external crate dependencies.

Upgrade from `0.29.0` as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Full Rust CLI parity and retirement of Python runtime hooks and scripts (`crates/ratchet-{core,guards,cli}`, `hooks/ratchet-hook.sh`, #606, #664).** Retires `hooks/{guard,ci_watch,session}.py`, `hooks/ratchet_guards/`, and all `scripts/*.py` scripts. `hooks/hooks.json`, `adapters/{pi,opencode}/ratchet-guard.ts`, and `workflows/pipeline.{js,py}` now invoke `hooks/ratchet-hook.sh` and the compiled `ratchet` CLI exclusively, with fail-closed exit `2` on `pre-tool` and `--resolve` and SHA-256 verified on-demand binary resolution.
- **Native CI, release, and companion workflows (`.github/workflows/{ci,release,companion-canary,reusable-*}.yml`, `justfile`).** Dogfoods the compiled `ratchet` CLI across CI (`ratchet ci budget`, `ratchet ci already-proven`, `ratchet lane`, `ratchet bite --self`, `ratchet gate pins`, `ratchet gate ratchet-lowered`, `ratchet conformance`), release automation (`ratchet release bump`, `ratchet release check`, `sha256sum`), and weekly companion canary checks (`ratchet companions --check --require-installed`).
- **Ratchet `1.0.0` release and documentation overhaul (`README.md`, `AGENTS.md`, `docs/harness/*.md`, `skills/adopt/templates/reusable/`, #607).** Stabilizes the `1.0.0` CLI, `ratchetd` daemon, 5-panel TUI, universal 6-harness PreToolUse guard protocol, Instant Floor & Brownfield Shadow Mode adoption, Signed Stack Packs, blind holdouts & anti-tautology controls, executable formal verification & DST, cryptographic review attestations, and local-first fleet telemetry.

## 0.29.0

This non-disruptive pre-1.0 minor release ships the complete compiled Rust CLI, `ratchetd` incremental gate daemon, 5-panel TUI, executable formal verification and Deterministic Simulation Testing suite, tamper-resistant assurance controls and Ed25519 Software Assurance Certificates, 5-minute Instant Floor adoption, Brownfield Shadow Mode, Signed Stack Packs, local-first fleet telemetry, reusable GitHub Actions workflows, plain engineering UX, and plugin-agnostic companion hooks across pull requests #638 through #655. **100% backward compatibility with existing Python hooks, `justfile` templates, and `docs/process/binding.md` repositories is preserved**; Python retirement remains deferred to `v1.0.0`.

Upgrade from 0.28.1 as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Reusable GitHub Actions workflows and compact caller templates (`docs/adr/0129-*`, `.github/workflows/reusable-{ci,deep,merge}.yml`, `skills/adopt/templates/.github/workflows/`, #638).** Ships `reusable-ci.yml`, `reusable-deep.yml`, and `reusable-merge.yml` so adopted repositories can replace multi-hundred-line workflow files with 17–19 line caller templates pinned to the Ratchet release tag.
- **Zero-dependency Rust guard engine and 6-runtime golden parity (`docs/adr/0128-*`, `crates/ratchet-guards/`, `crates/ratchet-cli/`, `hooks/tests/test_guard_parity.py`, #639).** Implements `ratchet hook <event>` (~3 ms median `pre-tool` latency) with zero external crates and verifies 20-case golden parity across Claude Code, Antigravity, Grok, Codex, pi, and OpenCode.
- **Plain engineering UX, `/ratchet:spec`, and executable ADR tripwires (`docs/adr/0131-*`, `skills/{spec,conjecture,architecture}/SKILL.md`, `scripts/adr_tripwires.py`, #640).** Introduces `/ratchet:spec` (retaining `/ratchet:conjecture` as a silent alias), plain engineering language (`## Intent & Invariants`, two-fail competing-hypotheses debugging rule), and executable ADR tripwire checks.
- **Plugin-agnostic companion extensibility (`docs/adr/0130-*`, `scripts/companions.py`, `hooks/ratchet_guards/session.py`, `workflows/pipeline.{js,py}`, #641).** Adds `~/.ratchet/config.toml` support for user-defined session preambles and pipeline role hooks (`spec`, `implement`, `review`, `critic`) while keeping zero mandated plugins and preserving automatic detection of optional companions.
- **Declarative `ratchet.toml`, native Rust runner, blind holdouts, and Signed Stack Packs (`docs/adr/0132-*`, `docs/adr/0133-*`, `docs/adr/0134-*`, `crates/ratchet-{core,cli}/`, `packs/{rust-cargo,python-uv,ts-pnpm,go}/`, `skills/holdout/SKILL.md`, `scripts/universe.py`, #647 rolling up #642, #643, #644).** Ships declarative `ratchet.toml` with 13+ native CLI subcommands and `ratchet migrate` / `ratchet docs`, blind spec-first holdouts write- and read-locked from implementers via `[ratchet:holdout-lock]` with universe accounting, and Ed25519-signed first-party stack packs verified against `packs/registry.pub`.
- **Anti-tautology gate, immutable `tests/ground-truth/**`, and black-box vs white-box mutation split (`docs/adr/0136-*`, `scripts/anti_tautology.py`, `hooks/ratchet_guards/`, `crates/ratchet-guards/`, #645).** Rejects tautological self-referential assertions, locks existing `tests/ground-truth/**` files in both Python and Rust guards, and separates black-box contract mutation scores from white-box unit tests.
- **High-assurance verification catalogue (`docs/adr/0135-*`, `skills/method/application-types.toml`, `scripts/high_assurance.py`, #646).** Adds 7 high-assurance verification questions and deterministic checks covering error-envelope contracts, wire compatibility, SSRF guards, and bundle-size budgets.
- **5-minute Instant Floor adoption and progressive safeguard materialization (`docs/adr/0137-*`, `crates/ratchet-core/src/adopt.rs`, `skills/{adopt,safeguard}/SKILL.md`, #649).** Adds `ratchet adopt --apply` (stack detection, signed pack verification, immediate working floor) and `ratchet safeguard --apply` to materialize triggered safeguards on demand.
- **Brownfield Shadow Mode (`docs/adr/0139-*`, `crates/ratchet-core/src/shadow.rs`, `crates/ratchet-cli/`, #651).** Adds `ratchet adopt --shadow --apply` for zero-disruption observation on existing repositories, local-only `ratchet shadow-report` (never posts public comments or fails CI), and `ratchet enforce --apply` to graduate onto enforced Ratchet.
- **Local-first telemetry store, `ratchet stats`, and `ratchet fleet` (`docs/adr/0138-*`, `crates/ratchet-core/src/{telemetry,fleet}.rs`, #648).** Records gate timings, catches, and guard denials locally under `~/.ratchet/telemetry/` and scans local workspaces and configured SSH hosts with `ratchet fleet`.
- **`ratchetd` incremental gate daemon, polyglot workspace graph, and 5-panel `ratchet tui` (`docs/adr/0141-*`, `crates/ratchet-core/src/{daemon,workspace,tui}.rs`, `crates/ratchet-cli/src/{daemon_cli.rs,bin/ratchetd.rs}`, #652).** Watches `Cargo.toml`, `pyproject.toml`, `package.json`, and `go.mod` dependency graphs, serves warm `ratchet check` calls in ~11 ms, and renders a 5-panel live terminal UI.
- **Executable formal verification (`ratchet formal`) and Deterministic Simulation Testing (`DST`) (`docs/adr/0142-*`, `crates/ratchet-core/src/{formal,dst}.rs`, #653).** Adds `ratchet formal init`, `check` (content-addressed cache, BFS state-machine checker, TLC/Quint/Lean backends with `sorry`/axiom guard), `trace` (Mermaid `stateDiagram-v2` + runnable failing regression stub), and `dst` (`VirtualClock`, `FaultScheduler`, `SEED=<u64>` replay).
- **Out-of-band signed review attestations, Software Assurance Certificates, and gate catch-rate pruning (`docs/adr/0140-*`, `crates/ratchet-core/src/attest.rs`, `crates/ratchet-cli/src/attest_cmd.rs`, `scripts/attest.py`, #654).** Adds `[ratchet:attestation-lock]` across all 6 runtimes, `ratchet attest <keygen|review-sign|generate|verify|report>` with cross-verified Rust/Python Ed25519 in-toto/SLSA bundles, and empirical catch-rate pruning in `ratchet stats` and `audit.py --area gates`.
- **Deep Formal Verification: `trace-check`, `policy`, `refine`, and `conservation` (`docs/adr/0143-*`, `crates/ratchet-core/src/{trace_check,policy,refine,conservation}.rs`, `crates/ratchet-cli/src/formal_deep_cli.rs`, #655).** Adds runtime/OpenTelemetry/DST trace conformance (`trace-check`), exhaustive RBAC/ABAC verification with SMT-LIB2 export and `--compare` refactor equivalence (`policy`), lockstep model-vs-implementation refinement with delta-debug counterexample shrinking (`refine`), and exact `i128`/rational double-entry ledger verification (`conservation`).

## 0.28.1

This patch release completes Milestone 7 (`v0.28.1` Complexity-First Limits & Tier 1 Verification Wins) plus the compiled CLI delivery scaffold across pull requests #621, #631, #632, #633, and #634: replacing raw line/file cliffs with complexity-weighted soft escalation, adding diagnostic-matched bites and two-tier test-tamper protection, strengthening anti-bloat structural gates with early changed-code mutation, adding four Tier 1 deterministic verification checks, and shipping the zero-dependency Rust CLI scaffold with 4-platform release binaries.

Upgrade from 0.28.0 as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Rust CLI workspace scaffold, 4-platform release pipeline, and SHA-256 binary shim (`Cargo.toml`, `crates/ratchet-{core,guards,cli}`, `scripts/ratchet_bin.py`, `.github/workflows/{ci,release}.yml`, #621).** Adds zero-dependency `ratchet-core`, `ratchet-guards` (`guard-protocol v2` scaffold), and `ratchet-cli` (`--version` in ~3 ms, 100% `llvm-cov` coverage), cross-platform GitHub Release binary builds with `SHA256SUMS` (`linux-x86_64`, `linux-aarch64`, `macos-aarch64`, `macos-x86_64`), and `scripts/ratchet_bin.py` (`native-bin`) with fail-closed SHA-256 verification and deterministic offline fallback.
- **Complexity-weighted soft change escalation and retirement of hard raw line/file cliffs (`docs/adr/0124-*`, `scripts/{change_size,architecture,merge_ready,feature_preflight,bite,conformance}.py`, `hooks/ratchet_guards/session.py`, templates, #631).** Replaces hard raw function/file line cliffs and hard red `change-size` line/file failures with hard Tier 0 structural complexity/nesting/cohesion/coupling/parameter limits and soft `merge: owner` escalation keyed to added `decision_points` (default 100) and `architecture_parts` (default 4), automatically exempting net-negative refactors and pre-`life:deployed` greenfield builds while staying backward-compatible with legacy ceiling keys.
- **Diagnostic-matched bites, additive `test-contracts` guard, and `test-tamper` escalation (`docs/adr/0125-*`, `scripts/{project_bite,test_tamper,merge_ready,conformance,ratchet_run}.py`, `hooks/ratchet_guards/{manifest,records,hook,context}.py`, #632).** Rejects accidental crash signatures (`SyntaxError`, `ImportError`, `command not found`, etc.) as `FALSE BITE`, requires `expect` diagnostic patterns on new bites (recording legacy bites without `expect` into `quality/owed.toml` on upgrade), adds an additive-only PreToolUse `test-contracts` guard group (`tests/contracts/**`, `tests/regressions/**`, `tests/acceptance/**`, and immutable existing `tests/ground-truth/**`), and adds `scripts/test_tamper.py` (`test-tamper`) routing PRs that weaken or delete pre-existing test assertions to `merge: owner`.
- **Anti-bloat structural gates and early `changed-code mutation` (`docs/adr/0126-*`, `skills/method/{application-types.toml,tiers.md,code.md}`, templates, `scripts/{conformance,pages_lane}.py`, #633).** Activates `changed-code mutation` on `code:source` by default, adds diff-scoped zero-new-clones (`new-clone-introduced`), module cohesion LCOM4 and efferent coupling (`split-responsibility-module`), single-caller cross-file pass-through wrapper detection (`pass-through-wrapper`), and a Tier 1 `hotspot complexity did not rise` ratchet (`hotspot-complexity-rose`).
- **Tier 1 deterministic verification wins and skipped-test enforcement (`docs/adr/0127-*`, `scripts/{junit_slice,bite,conformance,pages_lane}.py`, `skills/method/{application-types.toml,tiers.md,code.md}`, templates, #634).** Adds `--no-skipped`, `--allow-skipped-prefix`/`--allow-skipped-reason`, and `--check-skipped` to `scripts/junit_slice.py` (with a built-in `bite.py` proof), and catalogues four new Tier 1 questions and bite proofs: `bounded query and call amplification` (`n-plus-one-query`), `test doubles match real adapters` (`fake-diverges-from-adapter`), `no skipped or assertion-free tests` (`vacuous-or-skipped-test`), and `documented flags and env vars match code` (`undocumented-or-stale-config-flag`).

## 0.28.0

This minor release completes Milestone 2 (`v0.28.0` Polish & Command Overhaul) across pull requests #614, #615, #616, #617, #618, and #619: 13x–40x session-hook speedups and Safety vs Method modes, an 89.7% cold-start context-tax reduction with a Tier-0 leaks gate, the live-monitoring UX bundle, an 8-command surface overhaul, reliable unattended `/ratchet:feature` and `/ratchet:drain` pipelines, and full self-dogfooding with modernized `evals/first-hour`.

Upgrade from 0.27.0 as the README's Upgrading section says (or run `/ratchet:upgrade`). These changes reach the project:

- **Live-monitoring UX bundle (`scripts/{parallel,report,loop_budget,mutation_plan,ratchet_run,build_cache,upgrade}.py`, templates, `skills/method/{tiers,code}.md`, #614).** Suppresses passing gate stdout on red runs (`--verbose` opt-in), deduplicates shared-report producer failures across readers, subtracts `fcntl.flock` report-wait time from slow-gate blame, adds `--fail-fast` / `tier0_fast_gates` barrier on pre-commit and a stack-neutral `just fmt` recipe, surfaces `<5s` Tier-1 gates for `check-push` promotion, exempts `## Test paths` from duplication checks, adds >30% shard-skew diagnostics and cost-weighted LPT mutant sharding, emits standalone timing rows with `--list`/`--version` in `ratchet_run.py`, and adds opt-in warm worktree build-cache inheritance.
- **Unattended `/ratchet:feature` and `/ratchet:drain` reliability (`workflows/{pipeline.js,pipeline.py}`, `scripts/{run_checkpoint,drain,merge,merge_ready,queue_notes,watch_ci}.py`, #615).** Replaces pre-Implement `guardEdits` aborts with full branch build and review routed strictly to `merge: owner`, runs `feature_preflight.py` directly in `pipeline.py` (0 LLM tokens) with child-process cleanup and `effort`/`phase` forwarding, adds atomic `.ratchet/runs/<ticket>.json` checkpoints and `--resume`, wires a bounded CI-fix loop with transient retry and `.ratchet/queue/quarantine.json` isolation, and lifts red `tier2`-on-`main` holds for PRs that explicitly fix and pass `tier2`.
- **Hook latency, Safety vs Method modes, and cross-runtime companions (`hooks/{guard,ci_watch,session}.py`, `hooks/ratchet_guards/*`, `scripts/{companions,route,plugin_pin,gatelib}.py`, #616).** Caches `committed_manifest()` by `(ref, ref_oid)` with lazy loading, adds a raw-stdin pre-import fast path in `ci_watch.py` (6.1x faster on `echo hi`), cuts adopted `SessionStart` 13.0x (`4074ms -> 313ms`) and `SubagentStart` 39.9x (`3901ms -> 98ms`), formalizes explicit **Ratchet Safety** vs **Ratchet Method** modes, prioritizes the active runtime's plugin root in `companions.py` so Antigravity nested slugs never leak into Claude Code/Codex/Pi, and prefixes runtime-neutral `[ratchet:<rule>]` verdicts with `Next:` recovery commands.
- **Command surface overhaul (`skills/{help,upgrade,doctor,dispute,status,drain,next,audit,feature}/SKILL.md`, `scripts/{help_cmd,doctor,dispute,status,route,audit}.py`, #617).** Adds `/ratchet:help`, `/ratchet:upgrade`, `/ratchet:doctor` (<1s pin-cache/latency/companion/CI-watch/worktree check + `--repair-pins`/`--prune-pins`), `/ratchet:dispute` (`list`/`show`/`resolve`), `/ratchet:status` (<1s dashboard), and splits `/ratchet:drain` from `/ratchet:feature`; upgrades `/ratchet:next` with `--summary`, blocked multi-path options, and `--fleet`/`--repo`; upgrades `/ratchet:audit` with `--fast`, `--area`, runtime/perf checks, `--fix-plan`, SARIF 2.1.0, and `--snapshot`/`--diff`.
- **Context-tax reduction, Tier-0 leaks gate, and uniform runner (`skills/method/*`, `evals/first-hour/first_hour/leaks.py`, `hooks/ratchet_guards/session.py`, `scripts/ratchet_run.py`, #618).** Compresses `## The stance` to a 547-byte behavioral card and splits `skills/method/SKILL.md` into a 2,844-byte routing index plus on-demand topic pages (89.7% cold-start drop: `32,880 -> 3,391` bytes), scrubs all stack/tool leaks with a new Tier-0 `leaks` gate (0 leaks across 55 shipped skill files), resolves standalone doc contradictions, and unifies `ratchet_run.py` lookup when `CLAUDE_PLUGIN_ROOT` is unset.
- **Self-dogfooding, parallel self-tests, and modernized `evals/first-hour` (`AGENTS.md`, `docs/process/binding.md`, `quality/thresholds.toml`, `justfile`, `.github/workflows/ci.yml`, `.claude-plugin/icon.png`, `scripts/{conformance,bite}.py`, `evals/first-hour/`, #619).** Puts the plugin repo on `ratchet:method` with bounded ceilings, switches CI `proven` to `already_proven.py`, pins `@anthropic-ai/claude-code@2.1.337`, adds a 512x512 `.claude-plugin/icon.png` (0 validation warnings), parallelizes `conformance.py --self-test` (4.31x) and `bite.py` (3.78x) with `-j`/`--jobs` and `-k`, and adds `brownfield`, `standalone`, and `forge-upgrade` eval scenarios plus a fresh `v0.28.0` baseline.

## 0.27.0

This minor release completes Milestone 1 (`v0.27.0` Stop the Bleeding) across pull requests #608, #609, #610, #611, and #612: AST-backed inline Python analysis, closure of guard-path, merge-judge, and adapter bypasses, safe temp-worktree cleanup, pipeline schema and CI-watch hardening, and core script reliability fixes.

Upgrade from 0.26.0 as the README's Upgrading section says. These changes reach the project:

- **Pipeline companions schema and CI-watch hardening (`workflows/pipeline.js`, `scripts/watch_ci.py`, `hooks/ratchet_guards/ci_watch.py`, `skills/feature/SKILL.md`, #608).** Restored `companions` in `PREFLIGHT_SCHEMA` and `preflightPrompt()` with a schema-to-code parity test; hardened `scripts/watch_ci.py` with `--register-wait`/`--wait`, exit `1` when zero runs register, and per-job failure cards; added `fcntl.flock` locking, `gh pr ready` tracking, `git push` refspec handling, Antigravity `args.Cwd` support, `--cwd`, and timeout budgets in `ci_watch.py`; replaced `gh pr checks` in `skills/feature/SKILL.md`.
- **AST-backed inline Python guard and interpreter bypass closure (`hooks/ratchet_guards/interpreters.py`, `hooks/ratchet_guards/git.py`, #609).** Replaced regex-only inline Python checks with an AST analyzer behind a linear-time pre-screen, fixing false positives on `str.replace()`, read-only `subprocess`, temp-dir `cwd=`, and prose dots while closing `os.symlink`, `os.link`, `Path.symlink_to`, `hardlink_to`, numeric `os.open` flags, `os.write`, and Node `cpSync`/`symlinkSync`/`linkSync` bypasses; allowed `git filter-branch --help` and `git filter-repo --help`.
- **Core script reliability fixes (`scripts/{gatelib,coverage_groups,gate_cache,changed_tests,route,drift,telemetry_sink,markdown_text,project_bite}.py`, #610).** Added shared `atomic_write` and `is_ci` helpers in `gatelib.py`; fixed union line/branch hit-map merging and multi-language `_has_executable_code()` in `coverage_groups.py`; expanded `SKIP_DIRS`, added `OSError` guards, live capped streaming, and `--report` timing in `gate_cache.py`; added `shlex.split` and concurrent execution in `changed_tests.py`; unified locked `.ratchet/events.tsv` writes and thread-safe telemetry; fixed fence-aware markdown parsing; synced `pyproject.toml` version with `.claude-plugin/plugin.json`.
- **Guard-path, merge-judge, and adapter bypass closure (`hooks/ratchet_guards/{shell,git,bash,hook,manifest,writes,early,gitcall}.py`, `scripts/merge_ready.py`, `adapters/{pi,opencode}/ratchet-guard.ts`, #611).** Closed shell write bypasses (`curl -o`, `wget -O`, `sponge`, `awk -i inplace`, `tar -xf`, `unzip`, `patch`, `git apply`), `codex -c features.hooks=false`, attached `git -C/path` flags, and `.git/hooks/` writes; tightened `merge_ready.py` and Pi/OpenCode adapter fail-closed handling.
- **Disposable temp-worktree cleanup (`hooks/ratchet_guards/{hook,paths,interpreters,bash}.py`, #612).** Allowed `rm -rf`, `rmdir`, and pure Python tree removals (`shutil.rmtree`, `os.rmdir`, `os.removedirs`, `Path.rmdir`) targeting a linked git worktree or clone strictly under `/tmp` or `$TMPDIR` when `cwd` is outside the target, the target does not overlap the session checkout, and `.git` is not a symlink, while keeping edits inside temp worktrees denied.

## 0.26.0

This minor release holds pull request #582: `--head` branch SHA resolution and Antigravity `fullyIdle: false` background-task awareness in `hooks/ratchet_guards/ci_watch.py`, plus full `.github/workflows/*.{yml,yaml}` plugin-pin enforcement and automatic upgrade rewriting in `scripts/conformance.py`.

Upgrade from 0.25.0 as the README's Upgrading section says. These changes reach the project:

- **All-workflow plugin-pin conformance and upgrades (`scripts/conformance.py`, #582).** `check_plugin_pin` now walks every `.github/workflows/*.yml` and `*.yaml` file via `workflow_names(root)` instead of only `ci.yml`, `deep.yml`, `merge.yml`, and `weekly.yml`, so custom project workflows that check out Ratchet (such as `release.yml`) are held to `docs/process/binding.md` by `just conformance` and rewritten automatically by `scripts/upgrade.py --apply`.
- **Explicit `--head` SHA resolution in `hooks/ratchet_guards/ci_watch.py` (#582).** When `gh pr create -H/--head <branch>` is run from a checkout on another branch (for example `main` after pushing from a linked worktree), `_resolve_sha` resolves `<branch>^{commit}` (falling back to `refs/remotes/origin/<branch>^{commit}`, then `HEAD`) so CI watch tracks the PR's actual head commit.
- **Background-task awareness in Antigravity `Stop` hook (`hooks/ratchet_guards/ci_watch.py`, #582).** Allows turn yield when Antigravity reports `"fullyIdle": false` (e.g., while `scripts/watch_ci.py` is already running as an async background task), preventing wasted continuation prompts while still enforcing CI completion once `fullyIdle` becomes `true`.

## 0.25.0

This minor release holds pull request #580: harness-enforced PR CI watching via `PostToolUse` and `Stop` hooks (`hooks/ci_watch.py` and `hooks/ratchet_guards/ci_watch.py`, wired in `hooks/hooks.json`), a zero-dependency forge CI watcher (`scripts/watch_ci.py`), and explicit CI-watch requirements in `skills/method/SKILL.md`.

Upgrade from 0.24.0 as the README's Upgrading section says. These changes reach the project:

- **Harness-enforced PR CI watching (`hooks/ci_watch.py`, `hooks/ratchet_guards/ci_watch.py`, `hooks/hooks.json`, #580).** Adds `PostToolUse` and `Stop` lifecycle hooks for Claude Code and Antigravity (via `agy plugin import claude`) so agents cannot fire-and-forget non-draft pull requests: `PostToolUse` records `{branch, sha, repo, root, created_at}` in `<git-common-dir>/ratchet-ci-watch.json` after any successful non-draft `gh pr create` or `git push` to a branch with an open non-draft PR (skipping `--draft`, default branches, failed commands, and `.ratchet-ignore` repositories); `Stop` queries `gh run list --branch <branch> --commit <sha>` (never `gh pr checks`), blocks turn end while runs are registering or in progress (capped at 3 prompts per SHA), blocks once per failed SHA with the exact `gh run view <id> --log-failed` command so the agent fixes and pushes or reports the external blocker/dispute, clears the watch when green, and fails open offline or on non-`NO_TOOL_CALL` termination.
- **Zero-dependency forge CI watcher `scripts/watch_ci.py` (#580).** Ships a stdlib-only helper (`--branch`, `--sha`, `--repo`, `--wait`, `--poll`, `--log-lines`) that waits for forge workflow registration, watches every active run for `HEAD` via `gh run list` and `gh run watch`, prints concise per-workflow conclusions, and dumps `--log-failed` tails on failure.
- **Method stance and hand-over update (`skills/method/SKILL.md`, #580).** Updates `## The stance` (injected at `SessionStart` across all harnesses) and `### A change` to require watching the forge CI run for `HEAD` to completion after opening or updating a non-draft pull request.

## 0.24.0

This minor release holds pull request #578 (closing #577): a generic stack-agnostic local gate cache (`scripts/gate_cache.py`), input-scoped `--reuse-tree` and explicit `LOCK_UN` daemon-flock cleanup in `scripts/report.py`, faster template `justfile` plugin lookup and lazy `git config` job checks, a fix for prose-punctuation and string-delimiter `.` false positives in `hooks/ratchet_guards/interpreters.py`, `SIGTERM` partial-output flushing in `scripts/parallel.py`, new upgrade opt-in prompts in `scripts/upgrade.py`, and stack-neutral local-speed guidance across `skills/method/tiers.md` and `skills/safeguard/SKILL.md`.

Upgrade from 0.23.1 as the README's Upgrading section says. These changes reach the project:

- **Generic local content-addressed gate cache `scripts/gate_cache.py` (#578, #577).** Ships a zero-dependency local gate cache (`--key`, `--input <path[:.ext,...]>`, `--env`, `--version-cmd`, `-- <cmd>`) that auto-bypasses when `CI` or `RATCHET_NO_GATE_CACHE` is set, stays active under `RATCHET_BITING` so `just bite` proves input completeness, enforces a 2-second racy-git `mtime`/`ctime` stat-promotion guard, writes atomic per-gate JSON files (`os.replace`), and never caches failures.
- **Scoped `--reuse-tree` and daemon flock-leak fix in `scripts/report.py` (#578, #577).** Explicitly calls `fcntl.flock(lock, fcntl.LOCK_UN)` in `finally` on normal exit so detached daemons spawned by a producer cannot hold `.ratchet/reports/<name>.lock` after the producer exits (while preserving the `SIGKILL` mid-production lock invariant), and adds repeatable `--input <spec>` scoping for `--reuse-tree` so multi-stack repositories do not invalidate unrelated shared reports on edits outside a producer's inputs.
- **Template `justfile` startup optimizations (`skills/adopt/templates/justfile`, #578, #577).** Checks `$root/$safe_ver` across all six plugin search roots before walking `$root/*/` sibling directories (preserving full cryptographic `treeof` verification against forged `RATCHET_PLUGIN_CHECKED` markers), guards `configured_jobs` and `configured_hook_jobs` backticks behind `env_var_or_default(..., "__UNSET__")`, and exports `RATCHET_HOOK_JOBS` to eliminate redundant `git config` forks in child `just` invocations.
- **PreToolUse inline-interpreter `.` false-positive fix (`hooks/ratchet_guards/interpreters.py`, #578).** Excludes bare `.` tokens produced from prose punctuation (`).`, `` `. ``) and string delimiter calls (`.split('.')`, `'.'.join(...)`) while keeping destructive filesystem root paths (`shutil.rmtree('.')`, `os.remove('.')`, `'rm -rf .'`) blocked.
- **Interrupted gate output preservation and upgrade opt-ins (`scripts/parallel.py`, `scripts/upgrade.py`, `skills/method/tiers.md`, `skills/safeguard/SKILL.md`, #578, #577).** Flushes buffered partial stdout/stderr of still-running child gates on `BaseException` / `SIGTERM`, surfaces `report.py --reuse-tree`, `scripts/gate_cache.py`, and `scripts/junit_slice.py` under `Available opt-in capabilities` during upgrades, and documents stack-neutral warm local service fixture reuse, `suite`-reader empty-collection bite narrowing / `- Apart:`, and suppression-safe off-CI suite exclusion wording.

## 0.23.1

This patch release holds pull requests #574 and #575 (addressing #576 and #573): dynamic shard matching in `already_proven.py`, tier-1 `pages` lane filtering and file-level mutation shard caps in `ci_jobs.py`, cache-quota and immutable exact-cache conformance rules in `conformance.py`, same-run order-independent cache-restore tracking in `runrecord.py`, dirty working-tree scratch-base commits in `project_bite.py`, the shared `scripts/junit_slice.py` JUnit-slice reader, and stack-neutral CI efficiency guidance across `skills/method/tiers.md`, `skills/safeguard/SKILL.md`, and `skills/adopt/templates/docs/process/binding.md`.

Upgrade from 0.23.0 as the README's Upgrading section says. These changes reach the project:

- **Dynamic shard matching in `scripts/already_proven.py` (#574).** Computes expected shard counts for `tier1_sharded` jobs directly from the verified merge base and checked-out tree via `ci_jobs.long_matrix(root, long, count=count, base=base)` instead of hardcoding `- Shards: N`, and fixes `ci_jobs.stability_shards` to inspect git diff rather than filesystem existence so sparse-checkout `shape` and full-checkout `proven` agree.
- **Tier-1 `pages` lane filtering, per-gate shard caps, `tier2_long_matrix`, and file-level mutation sharding in `scripts/ci_jobs.py` (#574, #575, #576).** Adds `filter_tier1_shape` in `shape_planned` so `pages`-lane pull requests omit skipped code jobs while `already_proven.py` still refuses to skip default-branch push CI for them; adds `- Bite shards: N`, `- Mutation shards: N`, `- Stability shards: N`, and `- Mutation sharding: file|mutant` (capping file-sharded mutation jobs at changed product files so no empty VMs spawn); and emits `tier2_long_matrix` in `shape_tier2`.
- **Cache-quota guardrails, immutable exact-match caches, and same-run restore tracking (#575, #576).** `scripts/conformance.py` rejects `github.run_id` cache bloat outside `.ratchet/` on `actions/cache/save@` or `github.sha`+`github.run_id` keys, allows exact-match immutable `actions/cache@` steps (version- or input-pinned with no `restore-keys:` and no per-run key part) to pass both bare-cache and matrix-cache checks, and guides split jobs to pass their own cache paths to `cache_restore.py`. `scripts/runrecord.py` aggregates sibling `cache-restore` records within the same `RATCHET_RUN` using `max(bytes)` so a `0`-byte sibling job cannot clobber a non-empty restore.
- **Dirty working-tree base for relative bites in `scripts/project_bite.py` (#575, #576).** `commit_dirty_base` commits uncommitted working-tree additions into the scratch copy's `HEAD` (without mutating `.git/index`) before updating `default_branches`, so relative-count bites such as `test-counts` evaluate strictly against the current tree even when a branch adds more tests than the planted bite deletes.
- **Shared JUnit-slice reader `scripts/junit_slice.py` and CI efficiency guidance (#575, #576, #573).** Ships a stdlib `xml.parsers.expat` JUnit-slice reader (`--report`, `--match`, `--allow-skipped`) so safeguard gates can verify non-zero passing testcases from `suite`'s JUnit report while keeping direct narrow test execution for fast bites, and records CI efficiency and deadlock-prevention rules across `tiers.md`, `safeguard/SKILL.md`, and `binding.md` (cache-quota hygiene, conditional heavy setup, lean vulnerability scanners, default-branch rollback executable reuse, persistent Tier 2 cache directories, lean CI mutation escalation, lazy telemetry initialization, built-in test-runner hang timeouts, and custom runner-label allowlists).

## 0.23.0

This minor release holds pull request #571: diff-only gate scanning (`suppressions`, `markers`, `triggers`, `prose`), fast `content_id` and bounded `.ratchet/timing.jsonl` reads/trimming with exported `RATCHET_PYC_PREFIX`, Tier-1 `check-push` test coverage with local report reuse and conformance checks, and instruction-path guard parity plus optional mutation shard caps.

Upgrade from 0.22.0 as the README's Upgrading section says. These changes reach the project:

- **Diff-only scanning in `suppressions`, `markers`, `triggers`, and `prose` (#571).** Batches ERE validation in `scripts/suppressions.py` and `scripts/markers.py` into a single `git grep` check cached across `now`/`then`, restricts `rises`/`--staged`/`never` scanning to changed paths, and batches git blob reads via `gatelib.show_many` (`git cat-file --batch`) while scoping `scripts/triggers.py` and `scripts/prose.py` to changed paths against `base`.
- **Fast `content_id`, bounded timing reads, and exported `RATCHET_PYC_PREFIX` (#571).** `scripts/runrecord.py` computes byte-identical `content_id(root)` from `git ls-files -s -z` plus dirty/untracked files instead of hashing every tracked file in Python, adds 1 MiB tail-window reads and atomic symlink-safe `trim()` (2 MiB -> 1 MiB) wired into `scripts/parallel.py` and `scripts/loop_budget.py`, and exports `RATCHET_PYC_PREFIX` once in the template `justfile` (allowed by `scripts/conformance.py`) so child `just` recipes skip repeated `python3 -I` spawns.
- **Tier-1 `check-push` coverage, shared-part impact conformance, and opt-in local report reuse (#571).** `scripts/changed_tests.py` adds `--include-tier1` and `RATCHET_CHECK_PUSH=1` (wired in the template `justfile` and `hooks/ratchet_guards/session.py`) so `check-push` runs changed Tier-1 tests alongside Tier-2 suites. `scripts/conformance.py` checks that `check-push` covers Tier-1 tests when both Tier-1 and Tier-2 suites exist and that `### Impact triggers` is not `none:` when `## Architecture` declares shared parts. `scripts/report.py` adds opt-in `--reuse-tree` for local reuse of green shared reports matching `content_id` (disabled under `CI` and `RATCHET_BITING`).
- **Instruction-path guards for `.gemini` and `.agents/playbooks`, plus optional mutation shard cap (#571).** `hooks/ratchet_guards/early.py` guards `.gemini` (respecting `worktrees`) and `.agents/playbooks` alongside `.claude`. `scripts/ci_jobs.py` adds an optional `- Mutation shards: N` bullet under `## Speed` to cap `mutation-changed` matrix shards independently of `- Shards: N`.

## 0.22.0

This minor release holds pull request #569 (ADR 0123): mandatory `## Off-CI suites` and a structural shared-CI workload boundary that keeps scale benchmarks, wall-clock SLA tests, soak/stress suites, and hardware-dependent workloads out of shared CI runners while keeping them first-class one-command `justfile` recipes.

Upgrade from 0.21.0 as the README's Upgrading section says. These changes reach the project:

- **Off-CI suites and shared-CI workload boundary (#569, ADR 0123).** Adds `scripts/off_ci.py` and makes `## Off-CI suites` a mandatory section of `docs/process/binding.md` (`Suite | Entry point | Why off-CI | Excluded from CI by`, or `none: <reason>`), auto-inserted on upgrade by `scripts/upgrade.py --apply`. `scripts/conformance.py` verifies every declared off-CI `just <recipe>` exists in `justfile`, never appears in any CI tier list (`tier0_gates`, `tier1_gates`, `tier2_gates`, `push_gates`, `tier1_sharded`, `tier2_sharded`), is never reached by `tier0`/`tier1`/`tier2`, and is never invoked in `ci.yml` or `deep.yml`. Moves hardware-dependent `performance budget` (`just perf`) and `load` (`just load`) to Tier `off-ci` by default (requiring an explicit `- Benchmark runner:` in `## Speed` to bind them in Tier 2), skips `off-ci` gates during `bite-all` in `scripts/project_bite.py` while keeping `--gate <name>` runnable on demand, explicitly rejects hard per-test duration cliffs to avoid test-splitting golf, and adds CI-workload fitness checks to `skills/method/tiers.md`, `skills/conjecture/SKILL.md`, `skills/feature/SKILL.md`, `skills/method/pipeline.md`, and `workflows/pipeline.js`.

## 0.21.0

This minor release holds pull requests #562, #566, and #567 (ADRs 0120, 0121, and 0122): complexity-first limits and runaway change-size ceilings that stop line golfing; `high-consequence` critic promotion, live acceptance-spec execution, and a 5-class Cross-Boundary Interaction Rubric; and formal-model anti-rot discipline, a standalone Lean 4 theorem-prover lane, and panic-preserving bite failure previews.

Upgrade from 0.20.1 as the README's Upgrading section says. These changes reach the project:

- **Complexity-first limits and runaway change-size ceilings (#562, ADR 0120).** Raises adoption template defaults in `quality/thresholds.toml` to realistic vertical-slice autonomous ceilings (`product_files = 40`, `product_lines = 2500`) and true-runaway hard caps (`product_files_hard = 80`, `product_lines_hard = 5000`, `test_lines = 10000`). Updates `skills/method/code.md`, `skills/method/tiers.md`, `skills/adopt/templates/docs/process/binding.md`, and `skills/conjecture/SKILL.md` so Tier 0 limits center on strict cognitive/cyclomatic complexity and nesting depth, product function (~100–120 lines) and file (~1,200–1,500 lines) lengths act as generous runaway guards, test functions and test files are exempt from line-count cliffs, and multi-layer vertical slices are budgeted before implementation.
- **High-consequence critic promotion, live acceptance execution, and Cross-Boundary Interaction Rubric (#566, ADR 0121).** `scripts/feature_preflight.py` and `scripts/drain.py` now enable the independent adversarial `critic` role whenever `- Stakes: high-consequence` is declared (not only after `life:depended-on`). Embeds the 5-class Cross-Boundary Interaction Rubric (combined fault modes, temporal/bitemporal monotonicity & omitted predicates, multi-transaction atomicity, object-level/sub-tenant scope on writes & nested references, and live execution of touched acceptance specs) into `workflows/pipeline.js`, `skills/method/pipeline.md`, and `skills/feature/SKILL.md`, and requires executable acceptance/qualification specs (`.feature`/BDD) to be registered in `### Suites` for live `tests-changed` execution (`skills/method/tiers.md`, `binding.md` template).
- **Formal anti-rot discipline, Lean 4 theorem-prover lane, and panic-preserving bite previews (#567, ADR 0122; closes #563, #564, #565).** `scripts/project_bite.py` (`tail()`) now preserves a 3-line snippet around the first panic/error hint above the trailing 15-line window so `RUST_BACKTRACE=1` frames or stdout banners never clip `RED BEFORE THE FAULT` / `RED FOR ANOTHER REASON` root causes. Updates `skills/safeguard/SKILL.md`, `skills/method/tiers.md`, `skills/method/application-types.toml`, and `binding.md` template with formal anti-rot practices (`formal/manifest.toml`, Tier 0 `formal/audit.py`, `formal/model-bites.toml`, dual-seed/negative trace conformance, guard-protected `formal/SKILL.md`), standalone SHA-256-pinned Lean 4 proof guidance (`sorry`/axiom bans, `#print axioms` allowlist, `lean --run` differential bridge), and `CARGO_MANIFEST_DIR`/concurrency-barrier/Kani/`tla-rs` operational hygiene.

## 0.20.1

This patch release holds pull requests #559 and #560: dynamic CI shard sizing for `mutation-changed` and `test-stability-changed`, `ubuntu-slim` orchestration runners, and per-lane bite cache/jobs propagation with polyglot `reads` scoping.

Upgrade from 0.20.0 as the README's Upgrading section says. These changes reach the project:

- **Dynamic CI shard sizing for changed gates and `ubuntu-slim` orchestration (#560).** `scripts/ci_jobs.py` now scales `tier1_long_matrix` shard counts dynamically for `mutation-changed` (`min(max_shards, max(product_files, ceil(product_lines / 25)))`, minimum 1) and `test-stability-changed` (`min(max_shards, ceil(changed_test_files / 2))` from `## Test paths`, minimum 1) instead of falling through to full `- Shards: N` on small diffs. Workflow templates (`ci.yml`, `deep.yml`, `merge.yml`) switch lightweight orchestration jobs (`proven`, `shape`, `loop`, `speaks`, `merge`) from `ubuntu-latest` to `ubuntu-slim`, and `scripts/conformance.py` preserves clean auto-upgrades from legacy `0.9.2` and `0.13.x` templates.
- **Per-lane bite `RATCHET_JOBS`/`RATCHET_BITE_LANE`, `{lane}` cache expansion, and `reads = [...]` scoping (#559).** `scripts/project_bite.py` passes each lane's core budget (`RATCHET_JOBS`) into `registry.setup` via `Shell(setup_jobs=told)`, exports `RATCHET_BITE_LANE=<0..N-1>` into setup and gate runs, supports `{lane}` expansion in `scripts/build_cache.py` `shared` and `env` clauses for lane-isolated build caches (such as Cargo `target` / `sccache`), and adds optional per-`[[bite]]` `reads = [...]` globs so polyglot `--changed` bite runs only execute faults whose files overlap the diff.

## 0.20.0

This minor release holds pull requests #553, #554, #555, and #556: deep verification proofs, three new Tier 2 storage/resource/query-plan gates, and a stdlib TCP fault-injection proxy (ADR 0118); single-Python (`3.14`) test runs with static `3.11` floor checks (ADR 0119); `pstack` playbook velocity caps; preflight branch-ticket mismatch protection; and five fleet-proven sharding, guard, upgrade, and diagnostic fixes.

Upgrade from 0.19.0 as the README's Upgrading section says. These changes reach the project:

- **Deep verification proofs, Tier 2 catalogue rows, and `scripts/tcp_fault_proxy.py` (#555, ADR 0118).** Adds seven named proofs (`stateful-sequence-break`, `isolation-anomaly`, `blocking-migration`, `transient-storage-fault`, `aborted-request-leaks-lock`, `complexity-blowup`, `query-plan-regression`) and three new Tier 2 rows (`survives storage faults and aborted requests` / `just storage-faults`, `resists adversarial resource exhaustion` / `just resource-bounds`, `query plan holds at scale` / `just query-plans`) across `skills/method/application-types.toml`, `skills/method/tiers.md`, `skills/adopt/templates/`, and `scripts/pages_lane.py`. Ships zero-dependency `scripts/tcp_fault_proxy.py` (supporting `pass`, `reset`, `drop`, `delay`, and `close_after_bytes` modes over a localhost HTTP control endpoint) for deterministic storage-fault and mid-flight abort tests.
- **Single-Python runtime tests with static 3.11 floor guard (#555, ADR 0119).** Removes the duplicate Python 3.11 `test-floor` pytest job from `justfile`, `quality/thresholds.toml`, and `.github/workflows/ci.yml` while keeping `requires-python = ">=3.11"` statically guarded by `ruff` (`target-version = "py311"`) and `ty` (`python-version = "3.11"`).
- **Preflight refuses locking a branch that does not name the ticket (#556).** `scripts/feature_preflight.py` (`check_checkout`) fails the `branch` check and skips `record_start()` whenever `--branch` does not contain the numbered ticket's ID, preventing read-only readiness checks from silently arming `publish_check.py`'s one-ticket commit lock on another ticket's branch, and documents omitting `--branch` for read-only readiness checks.
- **Playbook velocity overrides (`skills/adopt/templates/.agents/playbooks/ratchet.md`) (#553).** Adds `check-playbooks.mjs`-verified overrides on `feature`, `bug-fix`, and `opening-a-pr` capping pre-PR independent review to a single pass and routing local iteration through `just check-push` on forge-backed repositories instead of repeating CI-only gates locally.
- **Fleet sharding, Antigravity slug hint, checkout guard, deep upgrade, and noisy-runner diagnostics (#554).** `scripts/project_bite.py` preserves `ALONE_WEIGHT` with measured `fault_hints` and accounts for shard-1 built-in `scripts/bite.py` overhead (`SHARD_ONE_OVERHEAD`) with high-shard tie-breaking; `scripts/companions.py` + `hooks/ratchet_guards/session.py` emit a data-driven Antigravity nested companion-slug note when installed companions have nested slash slugs; `hooks/ratchet_guards/bash.py` stops flagging file-restore `git checkout -- <path>` inside subshells/traps as branch switches; `scripts/conformance.py` (`with_deep_bite_timing`) auto-upgrades customized `deep.yml` `shape` jobs to share `.ratchet/bite-timing.jsonl`; and `scripts/loop_budget.py` appends a noisy-runner contention hint when 10+ gates simultaneously slow down by `>= 1.15×`.

## 0.19.0

This minor release holds pull request #551: standalone-first Ratchet with zero required dependencies and CI-proven, zero-tight-coupling optional composition across all eight subsets of `mattpocock-skills`, `pstack`, and `impeccable`.

Upgrade from 0.18.0 as the README's Upgrading section says. These changes reach the project:

- **Zero forced dependencies (`.claude-plugin/marketplace.json`, `.claude-plugin/plugin.json`) (#551).** Removes `"dependencies"` and `"allowCrossMarketplaceDependenciesOn"` from `marketplace.json` so installing `ratchet` installs Ratchet alone. Optional companion metadata now lives in `scripts/companions.py` (`OPTIONAL_PLUGINS`) and `scripts/companions.json`.
- **Detection-driven companion resolution and standalone fallbacks (`scripts/companions.py`, `scripts/companions.json`) (#551).** Uninstalled companion plugins resolve to `installed=False, slug=None` with pure standalone fallback instructions naming zero external plugins, while installed companions resolve automatically. Adds `companions.installed_plugins()`, `companions.check_playbooks(root)` (validating `.agents/playbooks/ratchet.md` via `pstack`'s `check-playbooks.mjs` when `pstack` is installed, silent no-op standalone), and registers `pstack:architect`, `pstack:blast-radius`, and `pstack:principle-attack-the-premise`.
- **Zero hardcoded companions in `workflows/pipeline.js` (#551).** Every `DEFAULT_COMPANIONS` slot defaults to `""` and enters purely through dependency injection from `feature_preflight.py`. Standalone runs execute with self-contained TDD, design, review, and visual verification rules and zero softening of any Ratchet gate or guard; composed runs automatically light up installed skills from `mattpocock-skills`, `pstack` (including `architect`, `blast-radius`, `interrogate`, `principle-attack-the-premise` on fix round 2+, and `benchmark-checklist`), and `impeccable`.
- **Standalone-safe routing, preflight, session, conformance, templates, skills, and README (#551).** `scripts/route.py` and `scripts/feature_preflight.py` resolve companion references dynamically so standalone users never see uninstalled `/mattpocock-skills:...` commands; `skills/init/templates/AGENTS.md` and `0001-adopt-the-ratchet-method.md` default to standalone Ratchet; `/ratchet:init` never auto-installs missing companions unasked and writes a minimal `docs/agents/issue-tracker.md` in standalone mode; `README.md` leads with standalone Ratchet and documents optional composition with `mattpocock-skills`, `pstack`, and `impeccable`.
- **8-subset composability matrix (`hooks/tests/test_composability.py`) (#551).** Mechanically verifies every subset of `{mattpocock-skills, pstack, impeccable}` in CI at 100% statement and branch coverage.

## 0.18.0

This minor release holds pull request #549: first-class four-plugin composition via a native `pstack` playbook extension (`.agents/playbooks/ratchet.md`), Antigravity nested companion slash-command slugs, a zero-friction `Spike and explore` lane with `.ratchet-ignore`, narrowed pipeline pauses (`FORK_TEST` and `designApprovalReasons`), and harness-aware setup guidance.

Upgrade from 0.17.2 as the README's Upgrading section says. These changes reach the project:

- **Aligned `poteto-mode` playbook (`skills/adopt/templates/.agents/playbooks/ratchet.md`) (#549).** Uses `pstack`'s native `extends: [feature, bug-fix, opening-a-pr, shipping]` extension mechanism so paired `pstack:poteto-mode` builds obey Ratchet's branch shape, `just check-push` / `just check`, `mattpocock-skills:tdd`, `mattpocock-skills:pr` + PR template, architecture boundaries, and `merge_ready.py` merge rule without fighting guards. `scripts/upgrade.py` surfaces adding this playbook as an opt-in on existing adopted repositories whose `AGENTS.md` names `pstack`.
- **Antigravity nested companion slugs (`scripts/companions.py`, `scripts/companions.json`) (#549).** Resolves `OWNER` companion skills installed under `.gemini/.../plugins/...` using Antigravity's `/<plugin>:<group>:<slug>` form (e.g. `/mattpocock-skills:engineering:to-spec`) while keeping Claude Code flat and `AGENT` references unchanged. Registers `prototype`, `improve-codebase-architecture`, `arena`, `interrogate`, and `correct`.
- **`Spike and explore` lane and `.ratchet-ignore` sentinel (`hooks/ratchet_guards/session.py`, `skills/method/route.md`, `README.md`) (#549).** Dropping `.ratchet-ignore` silences the `SessionStart` banner in scratch/prototype directories, `NO_STANZA` welcomes exploring freely before adoption, `route.md` adds Stage 0 (`Spike and explore`), and `README.md` adds a `Which lane fits?` table and `/ratchet:prune` command entry.
- **Reduced pipeline pause noise and `design` hold parity (`workflows/pipeline.js`, `skills/method/pipeline.md`, `scripts/queue_notes.py`, `skills/feature/SKILL.md`) (#549).** Syncs `FORK_TEST` between `workflows/pipeline.js` and `skills/method/pipeline.md` so reversible presentation choices no longer stall runs, narrows `designApprovalReasons()` so routine vertical slices (`layersTouched.length >= 2` without `spansMultipleParts`) auto-proceed, and adds `DESIGN = "design"` to `queue_notes.holds_of()` with hand-over guidance in `skills/feature/SKILL.md`.
- **Harness-aware setup and four-plugin precedence (`skills/init/SKILL.md`, `skills/adopt/SKILL.md`, `skills/architecture/SKILL.md`, `skills/method/SKILL.md`) (#549).** Removes Claude-only hardcoding for plugin discovery and `pstack-models.md` paths/tiers, documents Ratchet merge-safety precedence and the `mattpocock-skills:tdd` tie-breaker, and routes architecture/maintenance steps to `/mattpocock-skills:improve-codebase-architecture`, `pstack:arena`, `pstack:interrogate`, `pstack:correct`, and `mattpocock-skills:pr`.

## 0.17.2

This patch release holds pull request #547: fixing `bite-all` shard-partition skew via a shared `.ratchet/bite-timing.jsonl` snapshot across shards, enabling git `-M` rename detection in `mutation_survivors.py --changed --ranges`, and adding a PreToolUse PR-title guard on `gh pr create` / `gh pr edit`.

Upgrade from 0.17.1 as the README's Upgrading section says. These changes reach the project:

- **Shared immutable `.ratchet/bite-timing.jsonl` across `bite-all` shards (#547).** `scripts/project_bite.py --merge-timing DIR --out FILE` merges per-shard timing artifacts into one shared snapshot, `skills/adopt/templates/.github/workflows/deep.yml` restores/uploads one shard-independent `bite-timing` artifact in `shape`, downloads it into every `bite-all` shard, and merges/saves it in `speaks`. `scripts/conformance.py` and `templates/justfile` auto-upgrade `--timing .ratchet/timing.jsonl` to `--timing .ratchet/bite-timing.jsonl` so every shard computes the exact same partition.
- **Git rename detection (`-M`) in `mutation_survivors.py --changed --ranges` (#547).** Replaces `--no-renames` with `-M` so verbatim cross-crate file moves emit 0 changed ranges and edited moves emit only edited lines, avoiding full-crate mutant bursts on refactors.
- **PreToolUse PR-title guard (`hooks/ratchet_guards/gh.py`, `verdict.py`) (#547).** Validates literal `--title` / `-t` flags on `gh pr create` and `gh pr edit` in repositories binding `commits` against `type(scope): summary`, `<= 72` characters, and no trailing full stop before PR creation.

## 0.17.1

This patch release holds pull request #545: SessionStart and method guidance for `just check-push` on forge-backed repositories, a fast static `bites.toml` plantability check (`project_bite.py --check-plantable` / `ratchet_run.py bite-plantable`), and an actionable `origin/<default>` hint on `default-ref` guard denials.

Upgrade from 0.17.0 as the README's Upgrading section says. These changes reach the project:

- **`SessionStart` and `skills/method/SKILL.md` guidance for `just check-push` (#545, ADR 0113).** `hooks/ratchet_guards/session.py` (`check_push_note`) detects forge-backed repositories defining `check-push` alongside `.github/workflows/ci.yml` and reminds agents to iterate on `just check-push` and leave the full heavy matrix to CI.
- **Static `bites.toml` plantability check (#545).** `scripts/project_bite.py --check-plantable` (exposed via `scripts/ratchet_run.py bite-plantable`) validates every fault in `quality/bites.toml` plants cleanly in milliseconds without running any gate command.
- **Actionable `default-ref` denial guidance (#545).** `hooks/ratchet_guards/verdict.py` adds a `way_out` hint telling agents to run `git fetch origin <default>` and work against `origin/<default>` instead of moving the local default branch.

## 0.17.0

This minor release holds pull requests #533–#543: Tier-1 Antigravity version caching and fast pin lookup (ADR 0112), Tier-0 `--first` fail-fast barriers and forge-backed `check-push` (ADR 0113), timing-weighted `bite-all` sharding, fail-closed docs-only `deep` skipping, and split local/CI ceilings (ADR 0114), feature-branch rebase and clean `--force-with-lease` guard ergonomics (ADR 0115), `test-counts` retirement re-baselining (ADR 0116), `scripts/ratchet_run.py` CLI dispatcher with deterministic justfile simplification (ADR 0117), stack-agnostic helper scripts (`with_pgroup.py`, `staged_router.py`, `mutation_plan.py`), PR-title validation in `commits.py`, and automatic `0.17.0` upgrade propagation in `upgrade.py`.

Upgrade from 0.16.1 as the README's Upgrading section says. These changes reach the project:

- **Tier-1 Antigravity version cache, fast pin lookup, and pipeline stance (#533, #542, ADR 0112).** `hooks/ratchet_guards/session.py` caches installed plugin releases under `~/.ratchet/versions/<version>`, resolves `.git/ratchet-plugin` to the matching cached pin automatically, and honors cached pins in `unpinned()`. `skills/adopt/templates/justfile` (`plugin_choice`) checks `RATCHET_VERSIONS_DIR` and pre-filters by pinned version before hashing siblings, and `workflows/pipeline.py` injects the Ratchet stance.
- **Tier-0 `--first` fail-fast barrier and forge-backed `check-push` (#535, #541, ADR 0113).** `skills/adopt/templates/justfile` and `scripts/conformance.py` (`check_first_tier0`) automatically add `--first {{tier0_gates}}` to `check`, `check-fast`, `check-push`, and `check-deep` during `upgrade.py --apply` so fast Tier-0 failures never launch heavy Tier-1/Tier-2 builds, and introduce an optional `check-push` (`push_gates`) local sanity entry point for forge-backed repos.
- **Timing-weighted `bite-all` sharding, docs-only `deep` skip, and split local/CI ceilings (#536, #543, ADR 0114).** `scripts/project_bite.py` supports `--timing PATH` to pack bite shards by measured fault duration (auto-wired into `bite-all` by `conformance.py` during `upgrade.py --apply`). `scripts/pages_lane.py` and `scripts/ci_jobs.py --previous-deep green|red|none` skip heavy Tier-2 gates fail-closed on docs-only `main` pushes. `scripts/loop_budget.py` and `scripts/budget.py` support separate `local_seconds`, `ci_seconds`, and `cold_margin` ceilings.
- **Feature-branch guard ergonomics (#537, ADR 0115).** `hooks/ratchet_guards/refmoves.py` and `hooks/ratchet_guards/git.py` allow `git rebase --onto` on named feature branches and `git push --force-with-lease` on non-default feature branches whose branch diff touches zero guard paths.
- **`test-counts` retirement re-baselining (#538, ADR 0116).** `scripts/test_counts.py` allows intentional test count drops when backed by a `Retires:` ADR on the branch, and `scripts/merge_ready.py` routes those retirements to `merge: owner`.
- **Stack-agnostic mechanics and `audit.py` fast flags (#534, #539).** Ships zero-dependency `scripts/with_pgroup.py`, `scripts/staged_router.py`, and `scripts/mutation_plan.py` so repositories can delete duplicate local helper copies, and adds `--no-hook-probe` / `--hook-timeout` to `scripts/audit.py`.
- **`scripts/ratchet_run.py` dispatcher, PR-title validation, and `0.17.0` upgrade advisor (#540, #542, #543, ADR 0117).** `scripts/ratchet_run.py` provides a single CLI entry point for built-in plugin gates plus `--simplify-justfile PATH [--check]` to collapse boilerplate wrapper recipes onto `{{ratchet_run}} <command>` while preserving custom flags and conformance. `scripts/commits.py` validates `pull_request.title` from `GITHUB_EVENT_PATH` (scoped to `GITHUB_WORKSPACE`) so over-length PR titles fail before squash-merge breaks `main`. `scripts/upgrade.py` (`available_opt_ins`) surfaces all `0.17.0` opt-ins, simplifiable justfile lines, and replaceable repo-local helper scripts automatically.

## 0.16.1

This patch release holds pull request #531: fixing `coverage_groups.py --check-unrecorded` false positives on Rust repositories with `absolute = true` crate globs.

Upgrade from 0.16.0 as the README's Upgrading section says. These changes reach the project:

- **`--ignore` globs and declaration-only skipping in `coverage_groups.py --check-unrecorded` (#531).** `scripts/coverage_groups.py` accepts repeatable `--ignore <glob>` flags (so guarded `justfile` recipes pass test-file exclusions matching their coverage tool) and skips `.d.ts` ambient declaration files and declaration-only `.rs` files (no `fn` or `#[derive(`) when checking for unrecorded executable files in `absolute = true` groups.

## 0.16.0

This minor release holds pull requests #527, #528, and #529: anti-rot topology and hygiene floors (ADR 0107), vertical tracer-bullet slicing and function-centered module limits (ADR 0108), risk-tiered Program Design checkpoints with stack-neutral `ui-preview` (ADR 0109), structural-drift tripwires in `route.py` (ADR 0110), model-first formal verification with exhaustive bounded state-space conformance (ADR 0111), plus guard/script startup speedups and Antigravity plugin upgrade docs.

Upgrade from 0.15.34 as the README's Upgrading section says. These changes reach the project:

- **Anti-rot topology and hygiene floors (#529, ADR 0107).** `scripts/architecture.py` and `scripts/conformance.py` require `- Composition root:` in `docs/process/binding.md` (`## Architecture`), require non-oweable `topology` (`intra-part-cycle`, `adapter-wired-outside-root`) and `floor_proofs` bites in `quality/bites.toml` (`scripts/owed.py`), tighten `type-escape` (product `unreachable!`/`todo!`/`unimplemented!` panic escapes) and `silent-catch` (domain/invariant error-to-zero/sentinel collapses), require `--check-unrecorded` in `scripts/coverage_groups.py` and `templates/justfile` to reject dead/unmeasured `absolute = true` coverage groups, and reject empty-folder `untrusted-input` triggers.
- **Vertical tracer-bullet slicing and function-centered limits (#529, ADR 0108).** Method guidance and templates (`skills/method/{code,tiers,SKILL}.md`, `skills/adopt/SKILL.md`, `skills/feature/SKILL.md`, `skills/conjecture/SKILL.md`) hold function complexity (`<= 15`) and function length (`<= 60`) as primary modularity limits with a high file runaway cap (`~1000` non-blank lines) and guide vertical slicing over horizontal file splits.
- **Program Design checkpoint, `ui-preview`, and model-first formal flow (#529, ADR 0109, ADR 0111).** `workflows/pipeline.js`, `skills/method/pipeline.md`, `skills/method/questions.toml`, `skills/method/application-types.toml`, `skills/safeguard/SKILL.md`, and `templates/justfile` add the `programDesign` gate (with `architecture.program-design` owner question), `ui-preview` convenience recipe, and `touchesFormalModel` model-first flow requiring specs to be written and checked before code and conformance to exercise the exhaustive bounded reachable state space of real code against the model.
- **Structural-drift tripwires (#529, ADR 0110).** New `scripts/drift.py` wired into `scripts/route.py` (`--decline drift`) surfaces co-change coupling, commit hotspots, and file-cap crowding once recent product commits cross thresholds.
- **Faster guard hooks and Antigravity upgrade docs (#527, #528).** Guard modules lazy-load and batch git subprocess calls, and `README.md` documents `agy plugin upgrade`.

## 0.15.34

This patch release holds pull requests #523, #524, and #525: raising the template default `ceilings.change.test_lines` to `5000` (`2× product_lines_hard`), instructing agents to split oversized changes rather than line-golfing product code or weakening tests, and encoding guidance to split pure and service-backed units in local mutation runs.

Upgrade from 0.15.33 as the README's Upgrading section says. These changes reach the project:

- **Default `test_lines = 5000` and split-instead-of-golfing rules (#524, #525).** `skills/adopt/templates/quality/thresholds.toml` and ADR 0104 raise the default `ceilings.change.test_lines` from `3000` to `5000` (`2× product_lines_hard = 2500`, keeping headroom for unit, integration, and critic tests on coherent 1,000–2,500 line features). `scripts/change_size.py`, `workflows/pipeline.js` (`CHANGE_SIZE_RULE`), `skills/method/SKILL.md`, `skills/feature/SKILL.md`, and `skills/conjecture/SKILL.md` explicitly name `test_lines` alongside hard product ceilings as split triggers and forbid compressing formatting, weakening or deleting tests, or line-golfing product code or tests to squeeze under a ceiling.
- **Split pure and service-backed local mutation pools (#523).** `skills/adopt/SKILL.md` and `skills/method/tiers.md` advise splitting pure workspace units from service-backed or database-backed units in local mutation runs so pure units run at full worker concurrency instead of inheriting a shared-service concurrency cap, while keeping a low worker cap on tiny diffs where per-worker copy overhead dominates.

## 0.15.33

This patch release holds pull request #521: fixing `loop_budget.py` and `forge_runs.py` so sharded `plugin-pin` upgrade runs subtract each bite shard's own forced duration and match 3-part dynamic matrix job names to their timing artifacts.

Upgrade from 0.15.32 as the README's Upgrading section says. These changes reach the project:

- **Per-shard forced `bite` subtraction and 3-part matrix stems (#521).** `scripts/loop_budget.py` (`forced_from_records`) keeps the maximum `bite` duration across shards instead of overwriting with whichever timing artifact sorted last. `scripts/forge_runs.py` tracks per-shard forced durations (`forced_by_label`) in `read_artifacts()` for `compute_work_path()`, and `span_stems()` emits 2-part `<gate>-<shard>` prefixes for 3-part dynamic matrix names (`tier1-long (bite, 1, 8)` -> `bite-1`) so both per-shard forced subtraction and `machine_for_path()` match `timing-<gate>-<shard>` artifacts accurately.

## 0.15.32

This patch release holds pull request #520: a third answer to a surviving mutant, so a survivor that changes behaviour nothing needs is answered by deleting that code rather than by a test that pins it or a false claim of equivalence.

Upgrade from 0.15.31 as the README's Upgrading section says. These changes reach the project:

- **A survivor nothing needs is answered by deleting its code (#520).** `skills/method/ratchet.md` and `skills/method/SKILL.md` now ask, for each surviving mutant, whether the spec, the ticket or a caller needs the behaviour it changed. If something does, kill it with a test. If nothing does, delete that code: the deletion is an ordinary change, judged by every gate and the review. If the mutant is equivalent, register it as before. The mutation gate (`scripts/mutation_survivors.py`) now names all three answers in its message for an unregistered survivor. No gate's verdict changes and the register format is unchanged. ADR 0106 records the decision and what would show it wrong.

## 0.15.31

This patch release holds pull requests #516, #517, and #518: reporting the critical-path job chain in `forge_runs.py` loop-budget output, weighting heavy bite shards deterministically in `project_bite.py`, encoding generic CI sharding, mutation-speed, and cache-reuse rules in `skills/adopt` and `skills/method`, and switching Ratchet's own Python type checker to `ty` 1.0.

Upgrade from 0.15.30 as the README's Upgrading section says. These changes reach the project:

- **Critical-path loop diagnostics and heavy bite shard weighting (#518).** `scripts/forge_runs.py` formats and passes the critical-path job chain (`work path: <job> (<secs>) -> ...`) into `loop_budget.EvalOptions.wall_clock` so `loop: over:` names the exact bottleneck sequence directly. `scripts/project_bite.py` reads committed `quality/thresholds.toml` `[ceilings.seconds]` and `justfile` sharded targets (`tier1_sharded`/`tier2_sharded`) to assign deterministic default gate weights (explicit `bite.weight` still wins), isolates heavy faults (`weight >= 4`) in `_shard_units`, and threads the same hints through both `--shard` and `--shard-check`.
- **Generic CI sharding, mutation-speed, and cache-reuse guidance (#517).** `skills/adopt/SKILL.md` and `skills/method/tiers.md` encode stack-agnostic rules for round-robin Tier 1 sharding with tiny-shard coalescing, domain-scoped direct mutation tests, disabling property-test shrinking under mutation, keeping cold-compiling or service-booting tests out of unit mutation suites, concurrent multi-runtime shared-report producers with sibling process-group teardown, disabling debug symbols in dev/test/mutation profiles, read-only shared CI compiler caches vs per-job timing caches, and narrowing `code:doc-example` triggers to the example subtree.
- **Faster internal type checking (#516).** Ratchet's own dev toolchain and CI migrate from `mypy --strict` to `ty 1.0.0` with strict diagnostic rules enabled (internal repository change; no consumer workflow changes required).

## 0.15.30

This patch release holds pull requests #512, #513, and #514: watching exact repository file paths referenced in `bite.args`, adding an optional `env` clause to `- Build:` in `scripts/build_cache.py` so compiled stacks propagate compiler-cache wrapper variables into scratch copies and worktrees automatically, and encoding generic compiled-stack speed, `diff-coverage`, and worker-cleanup guidance across `skills/adopt` and `skills/method`.

Upgrade from 0.15.29 as the README's Upgrading section says. These changes reach the project:

- **Watch exact repo file paths referenced in `bite.args` (#512).** `scripts/project_bite.py` extracts exact repository-internal file paths from `bite.args` (handling `./` prefixes, `--flag=path` values, and `:line-range` / `::selector` suffixes while ignoring bare flags and never false-triggering on directory arguments) and records them as `from_args=True` targets so PRs editing a narrowed bite's target file catch bite drift immediately rather than waiting for the next guard-path PR.
- **Optional `env` clause on `- Build:` in `scripts/build_cache.py` (#514).** `- Build:` in `docs/process/binding.md` now accepts `; env \`KEY=value\`, ...` alongside `reuse shared \`ENV=dir\`` or `reuse moved`, injecting non-path compiler-cache wrapper/launcher environment variables into `project_bite.py` scratch copies, `drain.py` worktrees (`build_env`), and `probe_moved_cache()`.
- **Compiled-stack speed, `diff-coverage`, and worker-cleanup guidance (#513, #514).** `skills/adopt/SKILL.md`, `skills/method/tiers.md`, `skills/adopt/templates/docs/process/binding.md`, and `scripts/upgrade.py` encode generic guidance for excluding git-ignored build trees from directory scanners, keeping compiler flags identical across Tier 0 gates that share a build directory (and listing them in `- Apart:`), scoping/sharding compiled mutation runs with process-group cleanup, and keeping 100% changed-branch `diff-coverage` on absolute core units while allowing 100% changed-line + ratcheted branch floor + mutation on non-absolute I/O adapters in languages whose explicit error-propagation operators desugar into per-statement branches.

## 0.15.29

This patch release holds pull requests #509 and #510: cutting git subprocess overhead across `documents.py`, `gatelib.py`, and `route.py`, adding a generic `--touches` path check to `lane.py`, and speeding up Ratchet's own CI lanes and test suite.

Upgrade from 0.15.28 as the README's Upgrading section says. These changes reach the project:

- **Faster `documents.py`, `gatelib.py`, and `route.py` (#510).** `scripts/documents.py` checks `_prunable_citations(root)` before spawning `git log` in `due()` and short-circuits on the first stale pair. `scripts/gatelib.py` shares non-`None` `RAW` cache entries between `git()` and `git_strict()` and adds `ignore_prefixes` filtering to `has_other_local_branches()`. `scripts/route.py` filters feature branches via `ignore_prefixes` and skips `first_commit_time()` (`git log`) when at most one unowned branch is present.
- **Generic `--touches` check in `lane.py` and faster release/floor CI lanes (#509, #510).** `scripts/lane.py` adds `--touches <base> <paths...>` so workflows can detect when a PR modifies runtime or CI floor files without hardcoding stack-specific paths inside Ratchet, while Ratchet's own CI gates Python 3.11 runtime shards to floor-touching PRs/nightly/non-proven `main`, fast-lanes release metadata PRs, speeds up model/repo tests, and shrinks `test_shards` from 16 to 12.

## 0.15.28

This patch release holds pull requests #503, #504, #505, #506, and #507: preventing `Remove` collection-empty bites from false-triggering on normal edits, skipping `bite` in `parallel.py` when a targeted gate fails, dynamically sizing `tier1-long` CI shards from the change, preserving warm lanes and speeding up scratch restore in `project_bite.py`, and cutting git subprocess overhead across `merge_ready.py`, `route.py`, `conformance.py`, and `upgrade.py`.

Upgrade from 0.15.27 as the README's Upgrading section says. These changes reach the project:

- **Stop `Remove` bites false-triggering on edits and skip `bite` on failed targets (#507).** `scripts/project_bite.py` tags `Remove` fault globs as `removed_only=True` and matches them only against deleted paths (`git diff --name-only --diff-filter=D --no-renames -z <base>`) in `gate_paths_changed()` and `could_affect()`, so editing or adding files under broad collection-empty globs no longer triggers unrelated bites or inflates CI `bite_shards` while deletions and `plants()` empty-glob checks remain intact. `scripts/parallel.py` adds cycle-safe `bite_deps()` backed by `project_bite.changed_gates()` so `bite` waits for the gates it will prove in the same run and is skipped immediately (`bite: skipped (dependency <gate> failed)`) if any targeted gate fails.
- **Dynamic `tier1-long` CI shard sizing (#505).** `scripts/ci_jobs.py` emits a `tier1_long_matrix` output that shrinks `pages_lane`-skipped gates and untargeted or lightly targeted `bite` runs down to the shards they actually need (as low as 1 shard on normal PRs). `skills/adopt/templates/.github/workflows/ci.yml` and `scripts/conformance.py` (`regroup_hunks()`) wire `tier1-long` to `matrix.include` and per-entry `matrix.shards`.
- **Warm-lane anti-steal and faster scratch restore in `project_bite.py` (#504).** `scripts/schedule.py` and `scripts/project_bite.py` avoid stealing another active lane's `(command, args)` faults so consecutive clean-run reuse survives multi-lane scheduling, and `Copy.restore()` skips `git reset` and `ls-tree` when the scratch tree matches its clean snapshot (with fast-path containment when no symlinks exist).
- **Faster git reads and conformance/upgrade runs (#503, #506).** `scripts/gatelib.py`, `scripts/merge_ready.py`, `scripts/route.py`, `scripts/conformance.py`, and `scripts/upgrade.py` cache per-run git refs and file listings, share parsed binding/registry work, and cut redundant git subprocesses across `merge_ready`, `conformance`, and `upgrade.plan()`.

## 0.15.27

This patch release holds pull request #501: making ADR 0104's two-tier change-size ceilings unmistakable to agents at session start, in gate warnings, and across every planning and pipeline skill so coherent work is not unnecessarily split or trimmed to stay under the autonomous ceiling.

Upgrade from 0.15.26 as the README's Upgrading section says. These changes reach the project:

- **Announce autonomous vs hard change-size ceilings at session start and across skills (#501).** `hooks/ratchet_guards/session.py` injects a one-line `Change size (ADR 0104)` notice into `SessionStart` whenever a repository declares `product_lines_hard > product_lines` or `product_files_hard > product_files` in `quality/thresholds.toml`. `scripts/change_size.py` clarifies the warning band message (`passes green, requires owner merge (do not split or trim while within hard ceiling)`), and `skills/conjecture/SKILL.md`, `skills/feature/SKILL.md`, `skills/method/SKILL.md`, and `workflows/pipeline.js` explicitly distinguish the autonomous auto-merge ceiling from the hard stop/split ceiling.

## 0.15.26

This patch release holds pull requests #498 and #499: clustering same-`(gate, args)` bite faults onto the same CI shard so clean-run deduplication fires across sharded runs, adding repeatable `coverage_groups.py --only <glob>` filtering for narrowed coverage bites, and cutting git subprocess overhead in `route.py`, `triggers.py`, and `documents.py`.

Upgrade from 0.15.25 as the README's Upgrading section says. These changes reach the project:

- **Cohesive bite shard clustering, `[[bite]].weight`, and `coverage_groups.py --only` (#498).** `scripts/project_bite.py` clusters non-`whole` faults sharing `(gate, args)` onto the same shard in `slice_tasks()` so `#495`'s consecutive clean-run reuse eliminates redundant clean runs in sharded CI, and supports an optional positive integer `weight` on `[[bite]]` in `quality/bites.toml`. `scripts/coverage_groups.py` adds a repeatable `--only <glob>` flag (failing closed when zero measured files match, refused alongside `--write`, and scoping `--check-unrecorded`) so narrowed `coverage` bites can check only the planted file's group without re-running the full test suite.
- **Fewer git subprocesses in routing, triggers, and documents (#499).** `scripts/gatelib.py`, `scripts/route.py`, `scripts/formal_model.py`, `scripts/triggers.py`, and `scripts/documents.py` add a `has_refs()` fast-path to skip empty ref namespaces, short-circuit `settled()` when `counting` is empty, and batch `landed_since_pass()` into a single `git log` call — cutting git forks across routing checks and rebalancing Ratchet's own CI test shards.

## 0.15.25

This patch release holds pull requests #495 and #496: cutting `just bite` / `just bite-all` clean gate runs by up to one third via consecutive clean-run reuse and cross-lane snapshot digest caching, and accelerating `just conformance` and `scripts/upgrade.py` across every adopted repository.

Upgrade from 0.15.24 as the README's Upgrading section says. These changes reach the project:

- **Bite clean-run deduplication and snapshot digest sharing (#495).** `scripts/project_bite.py` reuses a lane's verified green `after` run as the next fault's `before` run whenever two consecutive faults on that lane share the exact `(command, args)` (`3k → 2k + 1` runs, preserving `NOT PROVEN` and `RED BEFORE THE FAULT` invariants), clusters same-`(command, args)` faults onto the same lane in multi-lane runs (`scripts/schedule.py`), and shares `expected_entries()` snapshot digests across lanes by `git write-tree` hash.
- **Faster conformance, upgrade, and plugin scripts (#496).** `scripts/conformance.py`, `scripts/markdown_text.py`, `scripts/timed.py`, `scripts/project_bite.py`, `scripts/suppressions.py`, and `hooks/ratchet_guards/committed.py` cache heading positions, TOML bite registry parsing, suppression regex validation, and per-run `git ls-files` listings, skip `timeout` shell tokenization on recipes that never mention `timeout`, and eliminate redundant git subprocesses — cutting `conformance.py --self-test` 5.1× (`104.2s → 20.3s`) and speeding up every `just conformance` and `scripts/upgrade.py` run.

## 0.15.24

This patch release holds pull requests #491, #492, and #494: speeding up `just bite` / `just bite-one` across every adopted repository, keeping single-lane bite ordering deterministic, and encoding the fleet-proven verification-speed defaults into `tiers.md`, `adopt`, and `safeguard`.

Upgrade from 0.15.23 as the README's Upgrading section says. These changes reach the project:

- **Faster bite proof scheduling, restore, and cache copies (#491, #494).** `scripts/project_bite.py` schedules parallel-lane faults longest-processing-time first (LPT) using recorded gate timings so slow faults start early instead of straggling at the tail (while preserving deterministic input order in single-lane `--jobs 1` runs, #494), and batches multi-file git restores through a single `git cat-file --batch` pipe instead of spawning `git show` per file. `scripts/build_cache.py` copies cached build directories with `cp -a --reflink=auto` (copy-on-write where supported, with a clean Python fallback).
- **Verification-speed patterns encoded in method and skills (#492).** `skills/method/tiers.md`, `skills/adopt/SKILL.md`, and `skills/safeguard/SKILL.md` now encode parity-verified in-process mutation runners, shared `suite` + `safeguards` reports, work-stealing/LPT scheduling, benchmark-free stability runs, tmpfs template databases and content-hashed test container reuse, bundled service entry points + existing-environment reuse in `test-counts`, and native compiled parsers with `$TMPDIR` green-only pass caches.

## 0.15.23

This patch release holds pull request #489: allowing strictly-tightening deletions of stale `[[survivor]]` entries in `quality/mutation-register.toml` to pass the merge judge without an owner hold or gate dispute, mirroring the existing ratchet-tightening rules for `quality/thresholds.toml` and `quality/owed.toml`.

Upgrade from 0.15.22 as the README's Upgrading section says. These changes reach the project:

- **Allow strictly pruning stale `quality/mutation-register.toml` entries (#489).** `scripts/mutation_survivors.py` adds `parse_register()` and points stale-entry diagnostics directly to deleting the stale entry, `scripts/merge_ready.py` (`more_than_pruned`) passes `quality/mutation-register.toml` changes that only delete existing `[[survivor]]` entries while still routing any additions, field edits, extra keys, or malformed TOML to the owner, and `skills/method/guards.md` documents the fourth guard-path tightening pass.

## 0.15.22

This patch release holds pull requests #484, #485, #486, and #487: unblocking private-repo squash-merge `proven` skips, fixing stale timing-cache poisoning in `already_proven.py`, adding optional `tier2_jobs` grouping in `ci_jobs.py` for `deep.yml`, and reducing Ratchet's own PR CI spend.

Upgrade from 0.15.21 as the README's Upgrading section says. These changes reach the project:

- **Support `tier2_jobs` grouping in `ci_jobs.py` (#487).** `scripts/ci_jobs.py` (`--deep` and `--deep --run`) now reads optional `tier2_jobs` alongside `tier2_gates` and `tier2_sharded` so `deep.yml` can collapse short tier-2 gates into a parallel `rest` or named `NAME=a,b` job (fully backwards-compatible when `tier2_jobs` is absent).
- **Scope cached timing checks to the candidate `run_id` in `already_proven.py` (#485).** `scripts/already_proven.py` now filters cached `.ratchet/timing.jsonl` rows to the candidate PR run's `run` ID so historical red timing rows from earlier runs never poison `proven` skips on `push: main`.
- **Grant `pull-requests: read` to `proven` in `ci.yml` (#484).** `skills/adopt/templates/.github/workflows/ci.yml` gives the `proven` job `pull-requests: read` so private repositories can look up squash-merged PRs via the GitHub API without 403 failures.
- **Consolidate Ratchet's own `gates` job and tune `test_shards` to 18 (#486).** Collapses the 7 short `gates` matrix jobs into one parallel `gates` runner, skips unused Python 3.14 `uv sync` on `test-floor` shards, and tunes `test_shards` from 20 to 18.

## 0.15.21

This patch release holds pull requests #478, #479, #480, #481, and #482: cutting CI runner spend across adopted repositories with zero quality loss by skipping `none:`/`later:` stub gates in `deep.yml`, supporting squash merges in `already_proven.py`, checking sharded recipes in `conformance.py`, speeding up `route.py`/`gatelib.py` git reads, and steering verification toolchains toward fast native verifiers with parity.

Upgrade from 0.15.20 as the README's Upgrading section says. These changes reach the project:

- **Support squash merges in `already_proven.py` and `ci.yml` (#482).** `scripts/already_proven.py` (`--head`) and `skills/adopt/templates/.github/workflows/ci.yml` (`proven`) now verify 1-parent squash merges alongside 2-parent merge commits against the PR run's recorded `base`, `head`, `tree`, full-lane status, and timing records, eliminating redundant `push: main` CI re-runs on squash-merged repositories.
- **Skip waiting `none:`/`later:` gates in `deep.yml` via `ci_jobs.py --deep` (#481).** `scripts/ci_jobs.py --deep` filters unbound `none:`/`later:` gates out of `tier2` and `tier2_long` in `deep.yml`, `scripts/justfile_text.py` (`echoed`) recognizes optional-parameter and `; exit 0` literal echo stubs, `skills/adopt/templates/.github/workflows/deep.yml` guards empty `tier2` matrices, and `scripts/conformance.py` auto-upgrades legacy `deep.yml` shape steps.
- **Cut redundant `git` calls in `route.py`/`gatelib.py`/`triggers.py` and optimize plugin CI (#480).** Per-call read-only `gatelib.cached_git()`/`cached_listings()`, combined `git status --porcelain=v2 --branch`, early short-circuits in `unowned_branches()` and `reviews_owed()`, parallel `shard-check`, 20-shard plugin CI, and fail-closed `proven` skipping on `main`.
- **Verify sharded recipes read shard variables and encode CI speed rules (#479).** `scripts/conformance.py` (`sharded_recipe_findings`) flags recipes listed in `tier1_sharded`/`tier2_sharded` that ignore `shard`/`SHARD` (preventing N× duplicate CI runs), and `skills/method/tiers.md` + `skills/adopt/SKILL.md` document lean mutation test runners, worker concurrency, matrix `if:` download gating, warm-cache benchmarking, and nested-config CLI excludes.
- **Steer verification toolchains toward fast native verifiers with strict parity (#478).** `skills/adopt/SKILL.md` and `skills/method/tiers.md` direct adopting and upgrading projects to benchmark fast native verifiers against baseline strict parity before adopting them.

## 0.15.20

This patch release holds pull request #476: fixing the `[[door]]` schema mismatch where `none`-declared one-way doors without `paths` caused the guard hook and merge judge to fail closed on every tool call, and validating `guards/manifest.toml` through the guard parser during `just conformance`.

Upgrade from 0.15.19 as the README's Upgrading section says. These changes reach the project:

- **Allow `none`-declared `[[door]]` tables without `paths` and validate manifests in conformance (#476).** `hooks/ratchet_guards/manifest.py` (`_door`) now accepts a `[[door]]` table that omits `paths` when it declares a non-empty `none = "<reason>"` string (matching `check_doors` in `scripts/conformance.py`), defaulting its `patterns` to `()`. `scripts/conformance.py` (`check_manifest`) now also parses `guards/manifest.toml` through `ratchet_guards.manifest.parse()` so any manifest the guard hook cannot load fails `just conformance` before merge instead of failing closed to `ask` after merge.

## 0.15.19

This patch release holds pull requests #473 and #474: steering formal verification toward fast, native single-binary model checkers with built-in trace conformance, and requiring adopting and safeguarding repositories to verify real code across all modeled actions against the unmodified formal model.

Upgrade from 0.15.18 as the README's Upgrading section says. These changes reach the project:

- **Require verifying real code against the unmodified formal model (#474).** `skills/adopt/templates/docs/process/binding.md` (`## Formal verification`), `skills/safeguard/SKILL.md`, `skills/method/tiers.md`, and `skills/audit/SKILL.md` now make clear that a formal model of the design alone or one or two hand-picked assertions does not satisfy `just formal`: projects must either run a verifier directly over the mirrored code, or drive every modeled action through randomized or property-driven multi-step traces of the real implementation validated against the unmodified model. `/ratchet:audit` now flags formal gates that skip full real-code trace conformance.
- **Prefer fast, native single-binary model checkers with built-in trace conformance (#473).** `skills/safeguard/SKILL.md` and `skills/method/tiers.md` direct agents binding `code:state-machine` or `code:concurrency` formal verification rows to check `PATH` first, prefer a fast native single-binary model checker with built-in structured trace conformance and no extra virtual-machine runtime, pin release versions by publisher checksum for fresh environments, and wrap execution in `scripts/timed.py`.

## 0.15.18

This patch release holds pull requests #469, #470, and #471: resolving the `prose` vs `conformance` heading-comment deadlock, adding a portable session-isolated timeout helper with a conformance guard against bare `timeout` in `justfile` recipes, and fixing `test_pages_lane.py` on `main` push CI runs.

Upgrade from 0.15.17 as the README's Upgrading section says. These changes reach the project:

- **Add `scripts/timed.py` and reject bare `timeout` in `justfile` recipes (#471).** `scripts/timed.py` runs time-capped commands in a detached session (`start_new_session=True`, `stdin=DEVNULL`) so terminal `SIGTTOU`/`SIGTTIN` freezes cannot occur, and tears down the entire process group (`SIGTERM` → grace → `SIGKILL`) on expiration (exit `124`) or external signal. `scripts/conformance.py` (`check_justfile_timeouts`) now flags any `justfile` recipe invoking `timeout` without both `--foreground` and `-k`/`--kill-after`, and the template `symbolic` and `fuzz` placeholders point at `scripts/timed.py {{cap}} -- ...`.
- **Ignore trailing HTML comments on Markdown section headings and bullets (#470).** `scripts/markdown_text.py` (`strip_comment`) strips well-formed trailing `<!-- ... -->` comments when matching headings and bullet values (wired across `markdown_text.py`, `change_size.py`, `plugin_pin.py`, `documents.py`, and `conformance.py`). Projects whose `GLOSSARY.md` avoids a mandatory binding heading word can now place `<!-- glossary: allow: ... -->` on the heading line and pass both `just prose` and `just conformance` without weakening their glossary.
- **Keep `GITHUB_EVENT_NAME` cleared across monkeypatch scope in `test_pages_lane.py` (#469).** Fixes a test-isolation bug where `monkeypatch.undo()` restored `GITHUB_EVENT_NAME=push` on `main`-branch CI pushes.

## 0.15.17

This patch release holds pull request #467, fixing `pre-commit` gate failures inside linked git worktrees where `git commit` exports `GIT_DIR` into the hook environment.

Upgrade from 0.15.16 as the README's Upgrading section says. These changes reach the project:

- **Strip repository `GIT_*` variables from gate environments while preserving `GIT_INDEX_FILE` (#467).** `scripts/parallel.py` now strips `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, and `GIT_PREFIX` before spawning child gates, and the template `pre-commit:` recipe in `skills/adopt/templates/justfile` unsets the same variables before invoking `just tier0-staged`. Tools invoked inside `pre-commit` that inspect another git repository (such as SDK version checks or package managers) are no longer hijacked by a linked worktree's `GIT_DIR`, while `GIT_INDEX_FILE` stays intact so `--staged` gates (`markers-staged`, `suppressions-staged`) continue to see partial commits accurately.

## 0.15.16

This patch release holds pull request #465, fixing a P0 bug in the Antigravity CLI PreToolUse hook adapter where every `write_file` and `edit_file` call failed closed with `force_ask` (`unreadable`).

Upgrade from 0.15.15 as the README's Upgrading section says. These changes reach the project:

- **Map Antigravity CLI `write_file`/`edit_file` arguments and append/replace-all semantics (#465).** `hooks/ratchet_guards/hook.py` (`ANTIGRAVITY_ARGS`) now maps Antigravity CLI's `Path`, `Content`, `Target`, `Replacement`, and `Append` parameters alongside the older IDE parameter names, defaults `edit_file` to `replace_all = True`, and routes Antigravity's exact edit/write tools into `hooks/ratchet_guards/records.py` (`written()`). Both `records.py` and `hooks/ratchet_guards/tickets.py` now handle `Append: true` on `Write`, eliminating false `unreadable` (`force_ask`) prompts on unguarded files, restoring `deny` enforcement on locked guard paths via `write_file`/`edit_file`, and letting additive edits to `GLOSSARY.md` and `docs/adr/**` pass cleanly.

## 0.15.15

This patch release holds pull request #463 (ADR 0105), closing the visual-verification gap in the feature pipeline so UI changes carry structured proof of live rendering and visual inspection from the very first commit (before and after `life:depended-on`).

Upgrade from 0.15.14 as the README's Upgrading section says. These changes reach the project:

- **Require structured visual verification evidence on UI changes (#463, ADR 0105).** `SPEC_SCHEMA` in `workflows/pipeline.js` (inherited by `workflows/pipeline.py`) now requires `touchesUI`, and `IMPLEMENT_SCHEMA` / `BUILD_SCHEMA` require `visualVerification` (`applicable`, `command`, `surfaces` with `target`/`screenshot`/`observation`, and `defectsFixed`). Implement and Fix prompts enforce a live-boot, scratch-screenshot, visual-inspection, and defect-fix feedback loop whenever UI is touched (keeping scratch screenshots out of git); Review receives `spec.touchesUI` and the latest `visualVerification` record to verify surface coverage and flag undeclared UI diffs; and `missingVisualVerification()` deterministically forces `verdict = "request_changes"` from commit #1 whenever UI verification is missing or incomplete.

## 0.15.14

This patch release holds pull request #461 (ADR 0104), making `change-size` measure added hand-written product lines only, exclude declared generated artefacts and whole-file recorded outputs, and escalate large coherent changes to the owner (`merge: owner`) before hitting a hard runaway ceiling.

Upgrade from 0.15.13 as the README's Upgrading section says. These changes reach the project:

- **Count added hand-written lines and add two-tier owner escalation for `change-size` (#461, ADR 0104).** `scripts/change_size.py` now measures `product_lines` and `test_lines` from added lines only (not `added + deleted`) so edits count once and deleting dead code never consumes budget. It also excludes optional `- Generated:` globs declared under `## Test paths` (validated against broad globs and path traversal by `scripts/conformance.py`) and whole-file rows of `## Recorded outputs`, both read strictly from the merge base. `[ceilings.change]` gains optional `product_files_hard` and `product_lines_hard` runaway ceilings (template defaults: `product_files = 25 / 60`, `product_lines = 1000 / 2500`, `test_lines = 3000`, backwards-compatible when omitted): changes between the autonomous and hard ceilings pass `change-size` with a warning, finish through `scripts/feature_preflight.py` and `workflows/pipeline.js`, and route to `merge: owner` (`size`) in `scripts/merge_ready.py`, while changes past the hard ceiling still fail red and split.

## 0.15.13

This patch release holds pull requests #456 through #459, adding a fail-closed `pages` lane for pure documentation changes (ADR 0103), shipping a native Python `workflows/pipeline.py` entry point with full parity against `workflows/pipeline.js`, exempting method-written `docs/features/**/verdict.json` records from `## Comments`, and excluding Markdown docs and ADRs from `change-size` product ceilings.

Upgrade from 0.15.12 as the README's Upgrading section says. These changes reach the project:

- **Fail-closed `pages` lane for pure documentation changes (#457, ADR 0103).** `scripts/pages_lane.py` classifies changes against the merge base (reading `docs/process/binding.md` and `guards/manifest.toml` from the merge base) and activates the `pages` lane only when every changed path is a non-guard Markdown page or `docs/features/*/verdict.json` outside `## What each gate reads`, `## Triggers`, `## Dependencies`, `## Image pins`, `## Test paths`, `## Formal verification`, and optional `- Pages exclude:` globs. `scripts/parallel.py` and `scripts/ci_jobs.py` still run every tier 0 gate, every method/conformance/documentation tier 1 gate, and any custom tier 1 gate while short-circuiting pure code, runtime, container, and dependency tier 1 gates. `scripts/already_proven.py` records `"lane": "pages"` and refuses to skip full default-branch push CI after a `pages`-lane pull request.
- **Native Python `workflows/pipeline.py` with full `pipeline.js` parity (#459).** Adds a self-contained `workflows/pipeline.py` entry point for harnesses whose workflow runner executes Python scripts with top-level `await`, delegating directly to the single-source `workflows/pipeline.js` definition so every prompt, schema, severity rule, fork test, quote check, and verdict forcing rule stays identical with zero drift.
- **Exclude Markdown documentation and ADRs from `change-size` product ceilings (#458).** `scripts/change_size.py` now excludes `**/*.md` and `**/*.markdown` from `product_files` and `product_lines`, keeping the ceiling focused on actual product code and preventing mechanical ADR regroupings or doc prune passes from tripping the ceiling.
- **Exempt method-written `verdict.json` records from `## Comments` (#456).** `scripts/comments.py` (`judgeable()`) now skips `docs/features/**/verdict.json` alongside Markdown documents so a repository's first `/ratchet:feature` or `/ratchet:prune` pull request does not fail conformance or force an edit to guard path `docs/process/binding.md`.

## 0.15.12

This patch release holds pull requests #453 and #454, fixing a P0 CI workflow bug where a skipped `proven` job silently skipped `tier1` and `tier1-long` on every `pull_request`, and smoothing `/ratchet:safeguard` binding ergonomics and config-refusal testing.

Upgrade from 0.15.11 as the README's Upgrading section says. These changes reach the project:

- **Prevent a skipped `proven` job from silently skipping `tier1` and `tier1-long` on pull requests (#454).** In `.github/workflows/ci.yml`, `tier1` and `tier1-long` depend on `shape` (which depends on `proven`, skipped on `pull_request`). Because their `if:` expressions lacked a status check function (`!cancelled()`), the workflow runner implicitly wrapped them in `success() && (...)` where `success()` checks all transitive ancestors — skipping every Tier 1 gate on pull requests. Both jobs now guard on `!cancelled() && needs.shape.result == 'success' && needs.shape.outputs.tier1[_long] != '[]'`, and `scripts/conformance.py` (`ci_proven_guard_findings` / `with_tier1_proven_guard`) detects and auto-upgrades affected workflows via `just upgrade`.
- **Verified `safeguard` `change-size` exemption, batch `bite-one`, `--refuses NAME=VALUE`, and safeguard/mutation guidance (#453).** `scripts/change_size.py` now exempts `chore(method): safeguard` branches from product-file and line ceilings only when every commit starts with `chore(method): safeguard` and `docs/process/binding.md` moves at least one `later:` row from the merge base to bound (never `none:`). `scripts/project_bite.py` (`--gate`) and the template `justfile` (`bite-one +gates:`) now accept multiple gates in one call so newly bound gates share `setup` and parallel lanes. `scripts/with_service.py` (`--refuses`) now accepts `NAME=VALUE` alongside `NAME` to test invalid values for settings that carry safe defaults. `skills/safeguard/SKILL.md` adds defect-at-binding guidance for ordinary gates, and `skills/method/tiers.md` documents scoping mutation runners over pure `## Absolute paths` modules to fast unit, property, and oracle suites.

## 0.15.11

This patch release holds pull requests #450 and #451, fixing 30-issue queue truncation and parent-spec scheduling in `route.py`/`drain.py`, keeping "the first one is free" true for `## Comments` on first-arrival triggered files, preventing adoption bite filename collisions, and making guard-blocked feature runs fail fast.

Upgrade from 0.15.10 as the README's Upgrading section says. These changes reach the project:

- **Paginate agent-ready issue lists, skip parent specs, and cache `gh issue view` reads (#450).** `scripts/route.py` (`tracker_tickets`) now passes `--limit 1000` to `gh issue list` so queues with more than 30 open agent-ready tickets do not silently drop their oldest/unblocked tickets. `agent_ready` now excludes open tickets referenced as `Parent` by another open agent-ready ticket (preventing parent specs carrying `ready-for-agent` from sorting ahead of their child tickets in both `route.py` and `drain.py`), and `fetched_ready` / `cached_runner` pre-seed and memoize `gh issue view` lookups across both `route.py` and `drain.py plan`.
- **Exempt first-arrival triggered files in `## Comments`, prevent bite path collisions, and fail fast on guard-path tickets (#451).** `scripts/conformance.py` (`check_comments_section`) now exempts unmatched tracked text files during their first-instance arrival under a `## Triggers` kind at the merge base until that change lands on the default branch (when `/ratchet:safeguard` adds their `## Comments` row). `/ratchet:adopt`, `/ratchet:safeguard`, and `skills/method/tiers.md` now cover `## Triggers` file patterns in `## Comments` upfront and require synthetic non-colliding filenames for `write` and new-file `patch` bites. `/ratchet:conjecture` now warns on tickets whose criteria require guard-path edits, and `workflows/pipeline.js` checks `guards/manifest.toml` first before drafting a full spec or running gates.

## 0.15.10

This release holds pull requests #432 through #448, introducing the `- Stakes: standard | high-consequence` profile with six universal high-consequence Tier 1 gates, adding default-deny authorization isolation and runtime log-redaction gates, hardening Codex plugin pinning and companion skill resolution, and fixing multiple field-reported gate and upgrade issues.

Upgrade from 0.15.9 as the README's Upgrading section says. These changes reach the project:

- **Add `- Stakes: standard | high-consequence` profile and six universal high-consequence Tier 1 gates (#447, #448, ADR 0101, ADR 0102).** Repositories can now declare `- Stakes: high-consequence` beside `- Life events:` to promote mutation testing (`code:source`), rollback verification (`code:stored-format`), and runtime log redaction (`code:entry-point`) to code arrival, hold changes to `## Absolute paths`, one-way doors, and altered recorded outputs for human owner review, and require six universal Tier 1 questions with nine named proofs (`execution determinism and replay`, `exact-value and unit safety` via `code:exact-quantity`, `differential oracle agreement`, `idempotency and concurrent write safety`, `fail-closed on stale or out-of-bounds input`, and `schema and ledger integrity`), plus formal execution-trace validation guidance. Standard repositories experience zero upgrade noise and may write `none: standard stakes` (no ADR) or omit those six rows.
- **Add `authorization and tenant isolation` and `sensitive data kept out of logs` gates (#446, ADR 0100).** Wires existing `code:access-control` triggers to `just authz-check` (proven by `unprotected-route` and `cross-tenant-read`) and `just log-redaction` (proven by `secret-logged`, triggered on `code:entry-point and code:access-control` under `standard` stakes and `code:entry-point` under `high-consequence`).
- **Protect pinned plugin records and harden Codex hook installation (#444).** Prevents stale or unpinned harness hooks from overwriting a repo's `.git/ratchet-plugin` pin, adds in-place adapter upgrade and `--remove` cleanup, and refuses installing hooks from temporary marketplace clones.
- **Centralize companion skill slugs and enforce registry in CI (#441, #445).** Centralizes companion skill slug resolution across skills and adds CI enforcement plus a weekly canary workflow.
- **Field reliability fixes (#432–#440).** Fixes `plugin-pin` release-tag cleanliness for excluded harness files (#432), lockfile diffing for added dependencies (#433), offline vs empty forge state in `route.py` (#434), cross-harness plugin cache fallback in the template `justfile` (#435), optional binding-declared `- Exclude:` globs for generated files in `suppressions.py` (#436), build-cache seeding from linked worktrees (#437), ignoring `.impeccable/questions/` in secret scans (#438), deduplicating shared-recipe gate faults in `project_bite.py` (#439), and avoiding glob expansion inside inline interpreter strings in `ratchet_guards` (#440).

## 0.15.9

This patch release holds pull requests #429 and #430, adding the read-only `/ratchet:audit` compliance command and documenting `merge_ready.py record` in `--help`.

Upgrade from 0.15.8 as the README's Upgrading section says. These changes reach the project:

- **Add `/ratchet:audit` compliance command and deterministic scorecard script (#430).** Adds `skills/audit/SKILL.md` and `scripts/audit.py` (`--root .`, text or `--json`, exit `1` on any red section) to produce a read-only 13-section Ratchet compliance scorecard (`conformance`, `plugin-pin`, `hooks`, `settings`, `incidents`, `triggers`, `life-events`, `formal-model`, `owed`, `opt-ins`, `budgets`, `records`, and `binding-review`). The `life-events` section reports declared events, fresh undeclared event signs, and previously-declined signs still in the tree, paired with semantic checks in the skill for standing `none:` / `later:` honesty, missed lifecycle events beyond file globs, guard/lockfile/test-path integrity, and bite strength.
- **Document `merge_ready.py record` subcommand and verdict fields in `--help` (#429).** `scripts/merge_ready.py --help` now documents the `record` subcommand and its verdict fields directly so agents and humans inspecting CLI help see the full interface.

## 0.15.8

This patch release holds pull requests #424, #425, #426, and #427, fixing the greenfield adoption CI deadlock on cold caches, smoothing first-hour `/ratchet:adopt` setup, and removing a stdout-ordering race in `test_with_service.py`.

Upgrade from 0.15.7 as the README's Upgrading section says. These changes reach the project:

- **Avoid failing `conformance` on cold CI cache misses (#427).** `scripts/cache_restore.py` now records `"miss": true` (and prints `cold miss`) when `actions/cache` passes `--hit ""` (no cache found for `key` or `restore-keys`), and `scripts/runrecord.py` (`record_restore`) ignores 0-byte cold-miss records. Fresh `main` pushes after adoption and post-eviction runs can now finish green and populate the cache instead of permanently deadlocking `tier1 (rest)`, while restored archives (`--hit true` / `--hit false`) that yield 0 bytes remain red.
- **Ignore CI `/ratchet/` checkout in `.gitignore` and smooth `/ratchet:adopt` prompts (#424).** `skills/init/templates/gitignore` now ignores `/ratchet/` so repo linters and file-size limits do not scan the CI plugin checkout directory, and `skills/adopt/SKILL.md` clarifies template copying, structured owner pickers, and `architecture.tools` on greenfield repos.
- **Carry tracker records on the adoption branch when `origin` exists (#425).** `skills/adopt/SKILL.md` now keeps the default branch aligned with `origin/main` during adoption by carrying uncommitted tracker records inside the adoption branch's `chore(method): adopt` commit rather than committing them ahead of `origin/main`.
- **Stabilize `test_with_service.py` `ENDS_FIRST` stdout ordering (#426).** `hooks/tests/test_with_service.py` now flushes child stdout before signalling `RATCHET_SENDING`, eliminating an intermittent CI race with the watcher thread's `older()` message.

## 0.15.7

This patch release holds pull request #422, refining bite-shard weighting so explicit slow `whole` faults are balanced cleanly above fast unnarrowed gates and multi-fault gates spread evenly across shards.

Upgrade from 0.15.6 as the README's Upgrading section says. These changes reach the project:

- **Weight explicit `whole` faults above unnarrowed gates and spread each gate across shards (#422).** `scripts/project_bite.py` (`fault_weight` and `slice_tasks`) now separates explicit `whole` faults (`WHOLE_WEIGHT = 8`) from fast unnarrowed faults without `args` (`UNNARROWED_WEIGHT = 2`), groups equal-weight tasks by gate name before deterministic `sha256` tie-breaking, and breaks equal-load bucket ties by task count. This prevents many fast unnarrowed gates (like `formal` or `comments`) from swamping slow whole-tree faults (`a11y`, `e2e`, `test`, `perf`, `load`, `config-refusal`) and ensures multi-fault gates spread evenly across every shard.

## 0.15.6

This patch release holds pull request #420, fixing loop-budget gate medians so over-budget runs name the gates that actually grew instead of tagging every unbounded gate as `(new)`.

Upgrade from 0.15.5 as the README's Upgrading section says. These changes reach the project:

- **Count unbounded gates and green pre-budget runs in loop medians (#420).** `scripts/loop_budget.py` (`gate_medians` and `classify_runs`) now accepts `"unbounded"` gate records alongside `"green"` and treats green pre-budget runs (`not judged` with `no budget is declared`) as valid baselines (keeping machine-noisy, unread, and red runs excluded). `scripts/forge_runs.py` (`read_artifacts`) now also marks `"unbounded"` CI timing records as passing instead of writing them as `"red"` into the `loop` job's cached history.

## 0.15.5

This patch release holds pull request #418, replacing hash-modulo bite sharding with deterministic static-weight LPT bin-packing to eliminate multi-minute shard skew in sharded `bite` / `bite-all` runs.

Upgrade from 0.15.4 as the README's Upgrading section says. These changes reach the project:

- **Balanced bite shards by static fault weight (#418).** `scripts/project_bite.py` (`slice_tasks`) now assigns faults across shards using deterministic Longest-Processing-Time-First (LPT) bin-packing weighted by tracked fault attributes (`tier == "2"` x2, `whole` or unnarrowed `not args` x4, `alone` x2; deterministic `sha256` tie-breaking). Every isolated CI runner computes the exact same 1-to-1 partition verified by `--shard-check`, spreading heavy whole-tree and `alone` faults evenly across shards instead of clustering them.

## 0.15.4

This patch release holds pull requests #414, #415, and #416, adding fast-first fail-fast gating to grouped CI jobs, fixing shard-variable leakage inside sharded bite runs, and aligning `upgrade.py`'s `offered` vs `owed` reporting with `conformance.py`.

Upgrade from 0.15.3 as the README's Upgrading section says. These changes reach the project:

- **Fast-first fail-fast phase in grouped CI jobs (#414).** `scripts/ci_jobs.py` passes `--first` to `parallel.py` for sub-second deterministic policy gates (`change-size`, `conformance`, `settings-check`, `incidents`, `guard-diff`, `triggers`) whenever a grouped CI job mixes fast and heavy gates (safely excluding `--alone`, `- Build:` consumers, and gates sharing `--serial` / `- Apart:` groups with heavy gates). Red policy checks in `tier1 (rest)` now fail in seconds instead of waiting behind multi-minute builds or scans.
- **Strip `SHARD` and `SHARDS` from inner bite gate environments (#415).** `scripts/project_bite.py` (`environment()`) removes `SHARD` and `SHARDS` alongside `RATCHET_RUN`, preventing sharded `bite-all` jobs from passing `--shard=K/N` into narrowed single-file inner gates.
- **Separate `OFFERED` findings from `owed` counts in `upgrade.py` (#416).** `scripts/upgrade.py` excludes `conformance.OFFERED` findings (such as `OWN_JOB_LIST`) from `quality/owed.toml` counts and renders them in their own `Offered (optional, not in quality/owed.toml):` block so `upgrade.py` and `conformance.py` report identical owed counts.

## 0.15.3

This patch release holds pull requests #411 and #412 (closing #409 and #410), eliminating unnecessary bite-lane serialization and inline-code false positives in `prose`.

Upgrade from 0.15.2 as the README's Upgrading section says. These changes reach the project:

- **Keep bite lanes parallel when helper recipes pass dynamic gate lists after `--` (#409, #411).** `scripts/schedule.py` (`passed`) no longer treats positional gate arrays after literal `--` (such as `tier0-staged`'s `"${gates[@]}"` or `_rest`'s `"${rest[@]}"`) as unreadable schedule flags when every flag before `--` is readable as text, restoring parallel bite execution while keeping conservative serialization when a flag before `--` is unreadable.
- **Ignore inline code spans and fenced code blocks in `prose.py` (#410, #412).** `scripts/prose.py` strips single- and multi-backtick inline code spans (leaving unmatched stray backticks intact) and skips Markdown fenced code blocks (` ``` ` and ` ~~~ `) so backticked file paths like `` `.next/cache` `` no longer collide with `GLOSSARY.md` Avoid lists.

## 0.15.2

This patch release holds pull request #407 (closing #405), fixing a live CI deadlock on `Local caches` in split CI runners and polishing `upgrade.py`'s opt-in output.

Upgrade from 0.15.1 as the README's Upgrading section says. These changes reach the project:

- **Break `Local caches` CI deadlock and skip cross-job `cache-missing` in split CI (#405, #407).** `conformance.check_cache_written()` now intersects recorded missing paths with the paths still declared under `- Local caches:` in `docs/process/binding.md`, so removing a path immediately clears stale cached `.ratchet/timing.jsonl` findings. `scripts/parallel.py` adds `--partial` (passed by `scripts/ci_jobs.py` for split CI matrix jobs) so partial `ci-job` runners do not record `cache-missing` for caches owned by other split jobs while still writing the `tier` record.
- **Keep `upgrade.py` opt-ins concise and visible (#407).** `scripts/upgrade.py` renders `Available opt-in capabilities` before verbose `Workflow differences` so opt-ins stay above tool-output truncation, and adds a one-line concrete `- Build:` example alongside the ADR 0095 grammar.

## 0.15.1

This patch release holds two field-driven fixes merged since 0.15.0 (#403 and #404), closing #402 and improving the upgrade and feedback-loop experience across all supported harnesses.

Upgrade from 0.15.0 as the README's Upgrading section says. The upgrade rewrites the `justfile`'s `treeof` check and updates the `binding.md` pin tree id together in one step. These changes reach the project:

- **Consistent `plugin-pin` tree id across all harnesses (#402, #404).** `scripts/plugin_pin.py` (`release_tree` and `copy_tree_id`) and the template `justfile`'s `treeof` exclude the five harness-managed manifest/lock files (`hooks/hooks.json`, Antigravity's root `hooks.json` and `plugin.json`, Codex's stripped `skills/init/templates/CLAUDE.md`, and pi's `package-lock.json`) alongside `.git`, `.claude-plugin/commit`, `.in_use`, `.orphaned_at`, and `__pycache__`. All five harnesses (Claude Code, Antigravity, Codex, pi, and Grok) and CI checkouts now hash to the exact same tree id with no `RATCHET_PLUGIN` override needed.
- **Upgrade surfaces unconfigured opt-in capabilities (#403).** `scripts/upgrade.py` inspects the upgraded project and prints a tailored, non-blocking `Available to adopt (optional, non-blocking):` checklist for high-value features not yet wired — ADR 0095 `- Build:` build-once and worktree cache seeding, ADR 0096 `### Impact triggers`, ADR 0088 `[ceilings.loop]`, and ADR 0097 `parser_fuzz.py` / `coverage_groups.py --check-unrecorded` — without altering exit codes, `In plain words:`, or `quality/owed.toml`.
- **`change-size` exempts generated snapshots and `mise` sub-lockfiles (#403).** `scripts/change_size.py` adds `quality/snapshots/**` and `.mise/locks/**` to `RECORDS` so machine-generated guard snapshots and `mise` tool sub-lockfiles do not count as hand-written product lines.

## 0.15.0

This release holds the 11 pull requests merged since 0.14.0 (#390 through #400), closing the remaining 3 open issues (#139, #272, #358) and introducing four new owner-approved verification capabilities (ADRs 0096 through 0099) alongside field-observed fail-fast improvements.

Upgrade from 0.14.0 as the README's Upgrading section says. Existing repositories without the new optional binding sections stay green, and new required `accessibility` proofs upgrade smoothly via `quality/owed.toml`. These changes reach the project:

- **Shared build caches across work trees, bites, and CI (ADR 0095, #358).** An optional `- Build:` bullet under `## Speed` names the build gate, cache paths, cold and warm times, reuse policy (`moved`, `shared`, or `none`), and consumer gates. `scripts/build_cache.py` parses and validates `- Build:`, seeds fresh work trees (`drain.py`) and bite copies (`project_bite.py`), and provides a moved-cache honesty probe (`build_cache.py probe`). `parallel.py` runs declared consumer gates after the build gate passes (`--after` and automatic `- Build:` consumer edges) and reports unexpected cold builds (`no cache`, `fresh tree`, or `cache rejected`). `route.py` surfaces slow unnarrowed bites as actionable `also:` proposals (amending ADR 0078), and `conformance.py` exempts `actions/cache/restore` steps from per-run key checks.
- **Fast-first phase gating in `parallel.py`.** `parallel.py --first GATE...` runs cheap deterministic gates first and halts before launching heavy gates if any `--first` gate fails.
- **Exit `3` means a gate could not judge (ADR 0094, #139).** `gatelib.UNJUDGED` (`3`), `parallel.py`, `project_bite.py`, `with_service.py`, `load_smoke.py`, and `bite.py` distinguish `could not judge` from green and red: exit `3` never passes a tier silently and never counts as `bites`, while red failures always take precedence. `load_smoke.py` prints the accepted-in-flight request count whenever resets are excused and exits `3` on the older unheld path when zero accepted requests were in flight.
- **Cutting another unit's steering file is the owner's merge (ADR 0093, #272).** `merge_ready.py` requires owner merge (`steering-cut`) when a change deletes or removes lines from another unit's steering file, while exempting whole-unit deletions under `documents.py expire` (ADR 0064), pure additions, and `never`-kind non-guard standing pages.
- **Shared-source changes run impacted suite tests in tier 1 (ADR 0096).** An optional `### Impact triggers` table (`Sources | Suite | Tests`) under `## Tests` lets `changed_tests.py` select and run impacted later-tier suite tests in tier 1 whenever shared shell, layout, router, or middleware files change.
- **Adversarial corpus checks and unrecorded-line coverage oracle (ADR 0097).** `scripts/parser_fuzz.py` tests custom repository parsers and comment listers against a deterministic 12-case adversarial byte corpus for crashes, hangs, non-determinism, and invalid lister records. `scripts/coverage_groups.py --check-unrecorded` flags tracked non-empty source files in `absolute = true` groups that are absent from coverage reports or have zero recorded lines.
- **Accessibility gates verify forced-colors and reduced-motion styles (ADR 0098).** `skills/method/application-types.toml` requires `proof = "forced-colors"` and `proof = "reduced-motion"` bites on bound `accessibility` gates (owed smoothly on upgrade via `quality/owed.toml`).
- **Pre-merge tier-2 budget projection and sharding warnings (ADR 0099).** `scripts/tier2_projection.py` projects bound tier-2 gate runtimes (including per-fault summation for `bite-all`) against their ceilings, warns at 80% share with a target shard count, and surfaces recommendations in `route.py`.
- **Upgrade and field fail-fast fixes (#390, #393).** Smoothed `v0.14.0` conformance upgrades (`with_ci_loop`, `with_loop_budget`, matrix cache restore/dedup), fixed numbered/bullet acceptance criteria in `ratchet_guards.splits`, made `merge_ready.py record` fail fast when steering docs still need expiry, and required `## Acceptance criteria` on safeguard defect and formal-upkeep tickets.

## 0.14.0

This release holds the 29 pull requests merged since 0.13.6 (#360 through #388), closing 22 issues (#99, #158, #175, #180, #197, #231, #238, #295, #297, #298, #299, #300, #302, #303, #305, #307, #308, #309, #310, #316, #354, #359). The largest change is ADR 0088: a slow feedback loop is now red where the work happens (locally and on pull requests) against the owner's declared loop budget, while tier 0 and tier 1 seconds ceilings report without skipping tier 1, and per-unit work counts guard regressions across any runner.

Before this release, slow loops drifted past generous single-run ceilings without pointing at what set the wall clock, CI re-ran every gate on a default-branch push that a pull request had just proved, `bite` and `bite-all` ran all faults in one job, `mutation-changed` mutated whole files rather than changed lines, and commit hooks ran full-tree scans on unstaged files.

Upgrade from 0.13.6 as the README's Upgrading section says. The upgrade moves the pin to 0.14.0 in the binding and workflows, rewrites unedited template workflows and recipes through conformance edits, and leaves hand-edited files green with owed items until updated. From an earlier version, the earlier 0.13 notes apply too. These changes reach the project:

- **The owner's loop budget is judged locally and on pull requests (ADR 0088, #308, #299, #197, #305).** `parallel.py` records machine load (`k`, `share`, `m`) and reaps orphan descendants cleanly while preserving exit code 3. `just check` and `just check-fast` pass `--budget loop` against `[ceilings.loop] seconds` (asked once as `loop.wait` in `questions.toml`), excusing runner machine load and a forced plugin-pin proof on the same run and tree. `ci.yml` sets `RATCHET_RUN` and adds a terminal `loop` job (`forge_runs.py loop`) that judges the pull request's work path (ignoring runner queue wait), turns red on over-budget pull requests, and warns on default-branch pushes. Every tier prints what set its wall clock (lanes full, one gate or `--serial` group leaving lanes idle, or schedule order loss) and flags runs at 1.3x or more their quiet-machine median with the gates that grew most. Conformance flags shared-report producers (ADR 0071) that ran more than once in one run.
- **Ceilings come from many runs, tier 0 and tier 1 report on time, and work counts block everywhere (ADR 0088, supersedes ADR 0010).** `budget --set` reads 5 to 10 qualifying green runs from `.ratchet/timing.jsonl` (`ceil(max * 1.25)` for seconds with no floor; `ceil(max * 1.1)` for `--work <count>`), never raising an existing ceiling, and offers lowering ceilings when runs fall to 0.8x or less. `ci.yml` and `deep.yml` cache `.ratchet/timing.jsonl` per job and pass `--over report` on tier 0 and tier 1 budget steps on every event so tier 1 is never skipped for time; tier 2 seconds ceilings block unless machine load explains the overrun. Gates may print `ratchet-work: <count> <number>` (including `tests-per-mutant` from `mutation_survivors.py`), enforced under `[ceilings.work.<gate>]` on every run with missing or zero counts red.
- **Default-branch pushes skip redundant CI when a pull request already proved the exact tree (ADR 0091, #297).** `ci.yml` adds a `proven` job backed by `scripts/already_proven.py` that records the merge parents and tree on pull requests and skips tier 0 and tier 1 on default-branch pushes only when a fresh, within-ceiling pull-request run settled the exact base and tree, failing safe on any mismatch or error.
- **Forge deep runs hold merges and wake cleanly via `workflow_dispatch` (ADR 0077, #316).** `merge.yml` reads deep-run verdicts via `forge_runs.py deep --answer` and holds merges on red tier 2 or unproven runs past `[ceilings.deep] unproven`; `deep.yml` runs `forge_runs.py speaks` and dispatches `merge.yml` when finished.
- **Fault proofs shard deterministically and target changed faults (#238, #307, #295, #175, #158).** `project_bite.py` adds `--shard K/N`, `--shard-check N`, per-fault `alone = true`, `bite: slowest:` reporting, `stage = true` for staged pre-commit faults, fault-level `--changed` targeting with `bite: deferred:` for unmapped non-pin causes, `forced` metadata on moved-pin proofs, pinned file descriptors with SHA-256 restore checks, and format-gate proof against `docs/features/*/verdict.json`. The template `justfile` adds `bite` to `tier1_sharded` and `bite-all` to `tier2_sharded` using `"${SHARD:-1}/${SHARDS:-1}"`, `deep.yml`'s `shape` job runs `--shard-check`, and conformance verifies slice coverage.
- **Faster inner loops and targeted tier 1 gates (#295, #354, #310, #303, #231).** Commit hooks run `tier0-staged` with `hook_jobs` (`RATCHET_HOOK_JOBS` / `ratchet.hook-jobs`) and staged `--staged` checks for `suppressions.py` and `markers.py`. `mutation_survivors.py` adds `--changed --ranges` and range-scoped `--only`, plus optional `duration` and `tests_completed` profiling (`mutation: profile:`). `scripts/test_stability.py` adds shuffled, no-retry `test-stability-changed` with `replay:` seed commands. `parallel.py` prints a slow-gate profiling hint from the binding's optional `Speed -> Profile` line, and method docs state the product-code vs every-file choice for `static security analysis`.
- **Expect tests and recorded outputs (ADR 0092, #300).** Added `scripts/expect_outputs.py`, `## Recorded outputs` in the binding, pipeline expect-test guidance, and merge-judge holding (`expect-output`) when a change alters an existing recorded output once `depended-on` is declared.
- **Stronger guards, upgrades, caches, and records (#359, #302, #180, #99, #309, #298).** Group-job timings cross-check a private `group.jsonl` log so sibling gates cannot spoof or truncate verdicts. The merge judge enforces pre-deployment `Flag:` answers and ADR 0061 agreement. Guard event logs carry a tamper-evident SHA-256 digest chain (`events.py --verify`). `acceptance.py` and `with_service.py` supervise worktree removal and parent exit (`PR_SET_PDEATHSIG`). `scripts/adr_renumber.py` and conformance diagnose ADR collisions and broken links. `scripts/cache_restore.py` reports restored CI cache bytes, conformance checks matrix cache keys and empty restores, and `upgrade.py` shows workflow template diffs on upgrade.

These changes are smaller:

- Fixed a daemon startup race in `hooks/tests/test_left_running.py` (#372).
- Documented per-file cache soundness in `skills/method/tiers.md` (#231).

## 0.13.6

This release holds the 8 pull requests merged since 0.13.5. The largest change is to CI. Tier 1 runs as a few jobs instead of one job per gate, and the upgrade rewrites an unedited `ci.yml` to that shape. Some changes are stricter than before, in the guard hook, the feature preflight, conformance and the graceful-stop gate, so read the list of changes that reach the project before you upgrade. Issues #296, #291 and #328 are closed. Issues #139 and #302 each gain a part here and stay open.

Work the drain set aside could turn another ticket's gate red (issue #328). When the drain closed a ticket, or removed the tree of an interrupted run, it kept the uncommitted work as a git stash, which is a commit under `refs/stash`. A gate that reads every commit a ref reaches also read that stash. So one parked ticket's work could turn that gate red for later tickets whose branches never held it.

The proof could run gates side by side that `check` keeps apart (issue #291). `bite` did not read the `--serial` and `--alone` flags that a project's recipes pass `parallel.py`. No lane was told its share of the cores either, so the lanes together could start more workers than the machine has cores.

The graceful-stop gate's verdict rested on timing (part of issue #139). It sent SIGTERM a fixed time after the load began and judged only the load's own requests. Nothing made sure that a request was inside the service at the signal, so a service that drops a request it holds could pass.

A named pull skipped a check that every other sync makes. On the default branch, `git pull origin main` passed on a line the guard cannot read, or after a command that may change what the remote names. A refused merge also said that a merge job merges a pull request, even where the default branch holds no merge workflow.

The pipeline asked for a switch the owner had declined (part of issue #302). Its spec role was told to put every new behaviour behind a flag, whatever the `Flag:` line said, and no role was told whether the project is deployed.

Upgrade from 0.13.5 as the README's Upgrading section says. The upgrade moves the pin to 0.13.6, in the binding's pin line and in the workflows that check the plugin out at it. From an earlier version, the earlier 0.13 notes apply too. These changes reach the project:

- CI runs tier 1 as the jobs that the `justfile`'s new `tier1_jobs` list names (ADR 0090). The upgrade adds that list, computed from the project's tier lists, ceilings, shard count and workflow steps. It also adds the `ci-job` recipe and its Entry points row. A `ci.yml` that is still the unedited template of any release from v0.13.0 to v0.13.5 is rewritten to the new shape, with its plugin checkout line and every other line kept. Tier 1 then runs `bite`, `rest`, a long job for each gate of `tier1_sharded` as before, and a job for each gate that has its own seconds ceiling or a workflow step of its own. In CI each gate inside a group job such as `rest` is held to the lower of its own seconds ceiling and the tier's, by its own time, as each gate's own job was in 0.13.5. A group's total time is held only to a ceiling under its job name. A gate whose time cannot be read gets a `not judged` line, and its exit still decides the job. Any other `ci.yml` is kept as it is, and the upgrade owes the change in `quality/owed.toml` with the template's difference. A `tier1_jobs` that is the project's own, such as a list of its own recipes, is kept word for word with its `ci.yml`, and conformance prints one `offered:` line. No owed or offered item turns the project red.
- A rewritten `ci.yml` starts tier 1 without waiting for tier 0. Both tiers must still be green to merge. To wait again, put `tier0` back in tier 1's `needs:`. A gate whose every Gates row says `none:` or `later:`, and whose recipe is only the one `@echo` line the template writes, gets no runner. The shape job prints a line that names each such gate. A gate whose recipe does anything else runs in `rest`. For a list in the plugin's form, conformance holds every tier 1 gate in exactly one job. A gate in a job of its own with no ceiling, no place in `tier1_sharded` and no step to need it is red, and its edit moves the gate into `rest`. To keep it alone, name it with the reason on the binding's new `- Own jobs:` line.
- On the default branch of an adopted project, the guard hook now refuses `git pull origin <default>` in two cases where it passed before. One is a line that holds what the guard cannot read, such as `GIT_DIR=` or `--git-dir`. The other is an earlier command on the line that may change what the remote names, such as `git remote` or `git config`. For this named pull, `git add`, `git commit`, `git log`, `git status` and a plain test run such as `just test` do not count, and neither does a commit message written with `$(…)` or a here-document. An earlier command that sets a variable, uses a `$` value other than in a commit message, names git or `.git` in any other way, or runs another git command such as `git reset` counts. A bare `git pull` or `git merge --ff-only` after an earlier command such as `git commit` or `just test` is refused as before. On the default branch of any other checkout, the hook asks. Run the pull in a tool call of its own. A `gh api graphql` call whose query comes from a file, through `--input` or `-F name=@file`, is asked about. Write the query on the command line, where the guard reads it. Where the default branch holds no `.github/workflows/merge.yml`, a refused merge names `just merge <branch>`, `just merge-ready --head <branch>` and the owner's own merge, and no merge job. A `-c color.*` or `-c advice.*` setting no longer turns a sync into a merge.
- The feature preflight refuses a binding whose `- Life events:` line holds a value it cannot read, such as `Deployed`, `deployed (since March)` or `none` with a reason after it. The check is `life-events`. Write `none`, or one or more of `deployed`, `irreplaceable-data` and `depended-on` joined by commas. The preflight also refuses `Flag:` lines that disagree, and a flag key over 80 characters. A part of a split that lacks an Operability line and names no parent, from a ticket that names one, is now refused with a line that quotes the `Parent:` line to add. The spec role, the ticket check and the review are now told whether the project is deployed, the parent's `## Conjecture`, `## Operability` and `## Answers`, and the owner's answer on the `Flag:` line. Where the owner chose to have the behaviour appear before deployment, no role asks for a switch.
- When the drain closes a ticket or removes the tree of an interrupted run, it sets the uncommitted work aside as one file under the git directory, in `ratchet-kept/<branch>/`, and writes no ref (ADR 0087). Its `kept:` line names the file. `drain.py restore <branch>` switches the checkout to the branch, or to the commit the work was on when the branch has moved, puts the oldest such file back there, and deletes the file once the checkout holds what it held. The restore refuses in one line, and writes nothing, when the checkout holds work of its own, or marks a path of the file assume-unchanged or skip-worktree. That line names `git update-index --no-<mark> -- <path>`. On a later failure it puts back what it wrote, keeps the file, exits 1 and names the command to run again. On each `clean` and `restore`, a stash that an earlier drain made is moved into such a file, when its message and the ticket's note prove the drain made it. Any other stash in the drain's form stays, and a line names `git stash pop --index stash@{<n>}`. A gate that reads files under the git directory still sees `ratchet-kept/`, so exclude that folder from it. A run that `/ratchet:feature` sets aside as `blocked` is still a git stash, so a gate that reads every ref still sees it.
- The graceful-stop gate holds a request across the signal where it can see the service take it (ADR 0084). When the load smoke names a route that takes a body, the gate sends the first such route one request, all but the body's last byte, and waits until it sees the service accept it. `--signal-after` seconds of load later it sends SIGTERM, then the last byte, and the service must answer with the bound status. A service that drops that request is red. While a request is held, the smoke counts no request that runs past `--timeout` and judges no floor. Where the gate cannot hold a request, as with no route that takes a body, it judges as before and prints `with_service: the gate judged the stop the older way, by the command's own requests, since <why>`. The upgrade does not rewrite a bound recipe. To have a request held, bind a route that takes a body and reads all of it before it answers. ADR 0084 lists what #139 still owes.
- `bite` keeps the schedule the recipes give `parallel.py` (ADR 0086). It reads every `--serial`, `--alone` and `--wide` a recipe passes, through the `justfile`'s variables. When it cannot read a recipe's call as text, it runs that recipe's gates with nothing beside them and prints one line that names the recipe and the words. Each proof gate is told its share of the cores in `RATCHET_JOBS`, which is the cores divided by the lanes, at least 1 and at most the cap. A gate that runs alone is told the cap. The proof runs as many lanes as before. A red that another lane could have caused, such as `RED BEFORE THE FAULT` or `TIMED OUT`, names the gates that ran beside it and the cure. The binding's Speed section takes three optional lines, `- Apart:`, `- Alone:` and `- Wide:`. `Apart` and `Alone` add to the recipes' flags in `check` and in the proof, and `Wide` in `check`. They take nothing away. The upgrade writes none of them. A gate that never reads `RATCHET_JOBS` runs as before.

These changes are smaller:

- The guard reads the default branch's ref, and each file it shows from it, once per tool call. Before, it read them again for each merge or cherry-pick on the line.
- `just ci-job NAME` runs one tier 1 job locally as CI runs it. A red group job names each red gate, and `just <gate>` reproduces it.
- One change touches only the plugin's own tests (#353).

## 0.13.5

This release holds the 22 pull requests merged since 0.13.4. Most of what reaches an adopted project is in the guard hook, the merge and the upgrade, and several of those changes are stricter than before. Read the list of changes that reach the project before you upgrade. Tickets #316, #302 and #99 each gain a part here and stay open.

A commit after a green final check was refused (issue #327). When the pipeline's preflight had written a branch's one-ticket start, a green `drain.py check --final` marked the queue note passed and left the start unpassed. The guard then denied a commit in the queue's work tree as `queue-final-check`. A green final check now passes the start too, and `open` and `update` close it first.

The guard did not read a heredoc body whose delimiter is unquoted (issue #46). Bash runs each substitution in such a body, so a body read with `<<EOF` that held `$(git push -f)` ran it, and the guard gave no verdict.

A product a gate boots could listen on every interface, and nothing said so (issue #54). The boot line had no way to name the host the ready URL uses.

Upgrade from 0.13.4 as the README's Upgrading section says. The upgrade moves the pin to 0.13.5, in the binding's pin line and in the workflows that check the plugin out at it. From an earlier version, the earlier 0.13 notes apply too. These changes reach the project:

- The upgrade writes more than the pin. It regenerates `.claude/settings.json`, keeping the project's own rules, and the deny list gains `Edit(/.git/ratchet-deep.jsonl)`. It replaces the step of `.github/workflows/merge.yml` that deletes a merged branch with the template's step, which keeps the branch while an open pull request targets it, or when the forge's answer cannot be read. If that step was edited by hand, the upgrade owes the change in `quality/owed.toml` instead. It also owes the line `.git/ratchet-deep.jsonl` in the `local-git` group of `guards/manifest.toml`. No owed item turns the project red.
- The guard hook refuses a merge an agent types, where it asked before (ADR 0082). This holds in a checkout whose default branch holds `guards/manifest.toml` and a `justfile` that defines `merge-ready` and `merge`, as an adopted project's does. It covers `gh pr merge`, a `gh api` call that merges a pull request, and, on the default branch, `git merge`, `git pull`, `git cherry-pick`, `git am` and `git read-tree`. The refusal names the way out. On a forge, the merge job merges a pull request once its checks pass, and `just merge-ready --head <branch>` prints each reason one waits. With no forge, `just merge <branch>` merges. A merge the judge leaves to the owner is the owner's to make. In any other checkout the hook asks, as before. On the default branch of any checkout, a merge of the branch it tracks, as in `git merge origin/<default>`, no longer needs `--ff-only`. A sync and a resume with `--abort` or `--continue` still pass there. A `git -c ...` sync of the branch it tracks, which passed before, now counts as a merge and is refused or asked about.
- The guard hook gives itself 7 seconds (ADR 0081). A tool call it has not finished judging by then is asked about with "The guard could not check this tool call". A refusal it found before then still stands. Make the tool call smaller. After a `cd` the guard cannot follow, it now also judges a relative path given to `git rm` or another git command, or written by an interpreter such as `python3 -c`, and refuses one that could reach a guard path. After a `cd` with more than 256 spellings, it refuses every relative write. Use an absolute path or `cd` to a literal directory.
- The guard judges each substitution in a heredoc body whose delimiter is unquoted. A command it refuses there is refused with a note to quote the delimiter, as in `<<'EOF'`. A body with an unclosed backtick or `$(` is asked about. Quoting the delimiter keeps the body as text.
- With no forge, the merge reads `.git/ratchet-deep.jsonl`. The new `just merge --deep` writes it. It runs `check-deep` on the tip of the default branch in a work tree of its own and appends a green, red or unrun line. A red that no later green covers holds every later merge for the owner, and the `next:` line says to merge what fixes tier 2, then run `just merge --deep` again. A line that does not parse holds every merge until the file is removed. After a merge, the `next:` line now names `just merge --deep`. `/ratchet:next` runs it in the background when a `next:` line names it, and `/ratchet:feature` runs it on `merge: wait`. With no record, nothing is held. On a forge, `merge --deep` refuses and points at the deep workflow. The merge workflow still passes the judge only the newest finished deep run, as 0.13.4 did, so a deep run still going holds nothing and #316 stays open.
- When a change gives a split part the agent-ready label, the merge judge rebuilds the part from its ticket on the default branch. If the part's `Parent:` line, its `## Parent`, `## Conjecture`, `## Operability` or `## Answers` section, or the spec it reads differs, the merge goes to the owner, and the reason names the piece. Write the part as the split writes it, or the owner merges it. Put an owner's note on a part under a heading of its own. A change that labels a part the 0.13.4 split wrote goes to the owner when the part's ticket has answers or a `Parent:` line, since that split did not carry them.
- A split part carries its ticket's `## Answers` and `Parent:` line, so the preflight reads the spec that line names, as it does for the ticket. A part whose ticket has a `Parent:` line the preflight refuses is refused too. Where carrying them would change how the part reads, `split` writes the part as before and says why.
- With local ticket files and no `origin` remote, `drain.py split` commits the parts on `records/split-<branch>` and lands them through the records merge, which judges the commit and runs `check`. If they cannot land, it exits 4 with a `not landed:` line that names the cause and the command to run again. During a merge or a rebase it files nothing and exits 2. A ticket blocked by a part that has not landed waits while a branch holds the part, and is refused otherwise.
- `drain.py open`, `update` and `check --final` stop when the one-ticket start in the git directory must change and cannot be written. Make that folder writable and run the command again.
- `/ratchet:feature` stops as `blocked` before the spec when a value it places on a command line is one git refuses, such as a base that starts with `-` or a branch named `HEAD`, or when the root is not an absolute path (issue #317).
- `with_service.py` replaces `{host}` in the boot line, its `--env` values and the command with the ready URL's host (ADR 0079). When the product answers on an address that is not loopback, a gate prints a note and its verdict does not change. `acceptance.py up` and `replay` refuse to start a session on such an address unless the justfile's `listens` names it. The upgrade writes none of this. To use it, put `{host}` in the boot line and copy the template's `listens` and `booted` lines. A boot line without `{host}` still boots, and the note and the refusal apply to it. Where the gate cannot see where the product listens, as on a system with no `/proc`, it prints a note, and `acceptance.py up` and `replay` refuse until the justfile's `listens` names each address.
- `bite` and conformance name a slow fault, one whose bite passes no `args` and whose recorded time is over the tier 0 ceiling (issue #294, ADR 0078). No verdict changes. Give the bite `args`, or `whole = "<reason>"` when it cannot narrow. A bite with both is red. `bite` appends one record per fault to `.ratchet/timing.jsonl`.
- An upgrade run on an open branch measures the owed ledger against the branch's merge base, and against `HEAD` on the default branch (issue #287). When the pin moves, it drops the entries the branch brought that one upgrade from that base would not write, and moves the others to the new pin. The plan names the branch to commit it on. `/ratchet:fill` step 6 takes the default branch's ledger only where it conflicts.

These changes are smaller:

- A pull request that targets a branch other than the default branch is held with a reason that says to change its target on the forge's page, which keeps it open (ADR 0083). The verdicts do not change.
- `merge_ready.py --deep` and `forge_runs.py deep --answer` read deep runs of every status, and `forge_runs.py speaks` is new. A `[ceilings.deep] unproven` bound in `quality/thresholds.toml` makes the judge print `merge: wait`, and `drain land` reads the reasons after it. No shipped template sets the bound.
- A forge answer or verdict record that is nested too deep or is not UTF-8 is read as unreadable instead of stopping the script. A `.ratchet/timing.jsonl` that cannot be written is named in a `not recorded:` line, and one that cannot be read no longer stops conformance.
- In an asked project that is not yet deployed, `/ratchet:conjecture` asks the owner whether new behaviour stays hidden until it is switched on, as `conjecture.flag`. It writes the answer under `## Answers` and a `Flag:` line under `## Operability`. The pipeline's roles are not yet given a parent spec's answers, and its spec role does not yet read whether the project is deployed, so #302 stays open.
- The acceptance proxy and the null product stop serving once whoever started the session is gone (part of #99, which stays open).
- ADR 0080 adds a rule to the tiers page, that no tier 0 or tier 1 gate rests on how much work fits in a number of seconds. No code changes. ADR 0088 is added as a record, and nothing builds it yet.
- Three changes touch only the plugin's own CI and tests (#335, #339, #341).

## 0.13.4

Five defects are fixed, and a tier ends sooner. Two of the defects are shared by every release from 0.12.4 to 0.13.3, and a real project's `/ratchet:feature` and `/ratchet:conjecture` runs found them. The upgrade check for this release found a third. From 0.13.0 on, an upgrade could owe a finding the project does not have and leave conformance red. Two of the changes are stricter than before, one in conformance and the `bite` gate and one in the feature preflight, so read the list of changes that reach the project before you upgrade.

`/ratchet:feature` could stop before the spec (issue #311). The pipeline's first step runs the feature preflight, and its command line held the script's path inside Markdown backticks. A shell reads backticks as a command to run first, so an agent that ran the line as written started the preflight with no ticket and then asked Python to open the ticket as a script. The run came back `blocked` on the `script` check, and its advice was to install a plugin that was installed.

`/ratchet:conjecture` recorded a digest of nothing (issue #312). The `- Criteria:` line holds a digest of the criteria a conjecture was drafted against, so that a later run tells from one command whether they changed. The command in the skill spelled a token that an agent harness replaces with the skill's argument. The command an agent ran therefore hashed no text, every line it wrote held `e69de29bb2d1d6434b8b29ae775ad8c2e48c5391`, and a conjecture never read as out of date after its criteria changed.

The upgrade owed a finding the project does not have (found by this release's upgrade check). `upgrade.py` decides what a project owes by running conformance in a copy of the project and at its base. That copy was a fresh repository with none of the project's history, refs or `.git/info/exclude`. In a project whose binding names a `- Synced:` commit, which `/ratchet:safeguard` writes once a formal model is bound, the copy raised "the '- Synced:' commit ... is not in this clone" and the upgrade wrote it into `quality/owed.toml`. In the project the commit resolves, so conformance was red on the entry ("an entry owes ..., which is no longer found"), and the `upgrade.py --apply` it named kept the entry. From 0.13.0 on, each upgrade of a project whose binding already named a `- Synced:` commit met this. The copy now borrows the project's objects and holds its refs, its HEAD, its shallow boundary, its `info/exclude` and the main work tree's HEAD reflog. No file in the project's `.git` changes.

A fault that no longer planted merged green (issue #306). A change could break a fault in `quality/bites.toml` and still merge green: a patch that stops applying, a `replace` whose text is gone, a `remove` glob that matches nothing. A pull request proves only the gates of tiers 0 and 1, so the deep run went red on a later, unrelated merge, and whoever merged next had to find the cause.

The feature preflight misread `## Operability` (issue #178). It took a sentence that begins with a line's name, such as `Flagged rows are red.`, as the `Flag:` line. It let a `none` with no reason through when markup surrounded it, as in `` `none` ``, `**none**` or `- none`. It refused a ticket that left out a line its parent spec states. It named `Parent: ../spec.md` as `.scratch/f/issues/../spec.md`, a path git cannot read.

A tier started its gates in the order it declares them (issue #197). A long gate declared late queued behind short ones, so a tier held to a time ceiling went red when the machine was a little slow.

Upgrade from 0.13.3 as the README's Upgrading section says. The upgrade moves the pin to 0.13.4, in the binding's pin line and in the workflows that check the plugin out at it. From an earlier version, the earlier 0.13 notes apply too. These changes reach the project:

- Conformance and the `bite` gate check that every `patch`, `replace` and `remove` fault in `quality/bites.toml` can still be planted, in the work tree as git sees it. They plant nothing and run no gate. A fault that already cannot be planted is written into `quality/owed.toml` by the upgrade, as `bite '<name>' of gate '<gate>' cannot be planted`, and does not turn the project red. That entry holds while later changes move why the fault fails. A later change that breaks a fault is red on its own pull request. A part of a fault whose file git does not see is not checked only when the registry has a `setup`, which may make that file in the scratch copy, and neither the merge base nor HEAD holds the file. Conformance and `bite` then print a `not checked:` line for it, and the full proof plants it. Without `setup`, a file git does not see is red.
- The feature preflight can refuse an agent-ready ticket it passed before. An operability line now counts only as its name and a colon, as in `Flag:`, `- Flag:`, `- **Flag:**` or `- **Flag**:`, so prose that only begins with the name is a missing line. The preflight refuses a `none` with no reason in any markup: `` `none` ``, `**none**`, `_none_`, `- none`, `none:`, `(none)`, `none: n/a`. A `none` followed by a reason passes, as in `none: the command only reads`. A new `parent` check refuses a ticket whose `Parent:` is absolute or resolves outside the repository. The cure is to state the line, or `none` and why, and to point `Parent:` at a spec inside the repository. A line the ticket leaves out is now read from its parent spec.
- The upgrade plans in a copy that shares the project's history, so a check that reads history answers as it does in the project. An upgrade now lists a true `formal_group` finding (a `- Model:` path outside the default branch's `formal` group) as red and exits 1, where it used to exit 0 and leave the project red. A true `default_branch` finding is now owed. No upgrade newly refuses. A project that upgraded to 0.13.0 through 0.13.3 and holds the wrong "not in this clone" entry has it dropped by this upgrade.
- A tier starts its longest gates first, from the times its last runs recorded. No verdict changes.

A conjecture whose `- Criteria:` line holds `e69de29bb2d1d6434b8b29ae775ad8c2e48c5391` is redrafted once, the next time `/ratchet:conjecture <ticket>` reads it. Whether its criteria changed since it was written cannot be known, so the redraft is the safe path. Every line under `## Answers` stays, and no question is asked unless the criteria now open a fork or contradict an answer. The skill will say the criteria changed since the conjecture was written, which may not be so. On a forge the issue is edited in place. With a local tracker the rewrite lands as any ticket write does, and a ticket that already carries the agent-ready label lands by the owner's merge.

- Every value the pipeline places on a command line a role runs as written is one quoted shell word: the preflight's script path, ticket, base and branch, and the quote check's script path. A space, a `$`, a quote or a backtick in any of them reaches the script unchanged.
- When the preflight prints no result, the failure says which side is at fault. A script Python cannot open is the install. Anything else is the command the pipeline built, and the advice is to report it.
- `scripts/criteria_digest.py` prints the criteria digest, and the conjecture skill runs it in place of the one-line command. Git computes the digest, as the one-line command meant it to, so a line recorded correctly still matches, in a SHA-1 and in a SHA-256 repository.
- The skill reads three outcomes. A digest is compared with the line. No criteria heading in the body means the criteria changed. A command that could not run is reported, and nothing is redrafted.
- The plugin's tests hold both classes. Each command line a role prompt shows is run through a real shell with hostile values, and no skill page may hold text a harness replaces with the skill's argument.
- A fault that cannot be planted is named with its gate, its file, what failed and the cure, as in `bite 'deep fault' of gate 'slow' cannot be planted: quality/bites/p.patch no longer applies: error: patch failed: src/code.txt:1; ...; make the patch again against the file as it is now`. Where a `replace` fault, or a `patch` fault that otherwise applies, changes a file git does not see, the cure says, if the file moved, to point `path` at its new name or make the patch again against it, or else to remove the bite and add one that plants.
- When a change reaches a tier 2 fault, `bite` names that gate and says each of its `patch`, `replace` and `remove` faults was checked to still plant. A `write` fault is planted only by the full proof. `bite-all` and `--gate` still plant each fault and report `THE FAULT WAS NOT PLANTED`, as before.
- A gate's expected time is the median of its last five times in the tier's `--report` file. A gate with no recorded time starts before the recorded ones, and equal times keep the order given, so a missing or unreadable record gives the declared order. `--alone` gates still run last, and under `--fail-fast` the gates start in exactly the order given. In CI the record starts empty, so a CI tier keeps the declared order until the record reaches the job (issue #197 stays open for that).
- The preflight's report names the ticket's parent as a path git reads, and says whether the binding declares the `deployed` life event.

## 0.13.3

A defect of 0.13.0 to 0.13.2 is fixed, which a real project's `/ratchet:fill` found. The fill binds the comments lister, and `just comments --record` writes every comment the project already has into `quality/owed.toml` as owed. On that project it wrote 1,917 entries, 11,493 lines. The tier 1 gate `change-size` counted the ledger as product code, so the fill change was red at 11,937 lines against a ceiling of 1,500. The change cannot be split, since only the change that binds the lister may record. A project with a few hundred comments hits it.

Upgrade from 0.13.2 as the README's Upgrading section says: the upgrade moves the pin to 0.13.3, in the binding's pin line and in the workflows that check the plugin out at it, and changes nothing else in the project. From an earlier version, the earlier 0.13 notes apply too. Land the upgrade before the fill.

If the fill's pull request is open when the upgrade lands, move its ledger onto the new pin, or `ratchet-lowered` is red on every `comments` entry. The fill skill's step 6 now says how: merge the default branch in, take its `quality/owed.toml`, run `just comments --record` again, then run `upgrade.py --apply` again to drop the entries the fill already settles. On a copy of the project, that path left the comments owed since 0.13.3, with `ratchet-lowered` and conformance green and `change-size` at 279 lines.

- `change-size` does not count `quality/owed.toml`, in either direction, as it does not count the method's records and the lockfiles (ADR 0076, amending ADR 0045). The ledger's growth is still held. `ratchet-lowered` is red on an entry a change adds, save on a pin move, in the change that binds the lister, or on a rename. The ledger is a guard path, and the merge judge passes it without the owner only when entries go and the pin does not move.
- A `/ratchet:prune comments` batch is sized by the comments it deletes and what encodes them, not by the ledger lines it drops. An owed comment holds about six ledger lines, so a batch under the ceiling now holds about seven times as many comments.

## 0.13.2

A defect of 0.13.0 and 0.13.1 is fixed, which an upgrade of a real project found in CI. Every upgrade from 0.12.x to either version was red on the tier 1 gate `bite`. The upgrade owes the bite gaps it cannot write, in `quality/owed.toml` under the rule `bites`, and conformance accepts them as owed. But `project_bite.py` read no ledger, so `bite` was red on the same gaps. Every such upgrade hit it, since the `comments` gate is new in 0.13.0 and no project upgrading from 0.12.x has a bite for it.

Upgrade from 0.13.0 or 0.13.1 as the README's Upgrading section says: the upgrade moves the pin to 0.13.2, in the binding's pin line and in the workflows that check the plugin out at it, and changes nothing else in the project. From an earlier version, the 0.13.0 notes apply too.

If a pull request that upgrades to 0.13.0 or 0.13.1 is still open, close it and upgrade the default branch afresh. Running the upgrade again on that open branch turns `ratchet-lowered` red on every entry the first upgrade owed (issue #287, to be fixed in 0.13.3).

- The bite gate excuses a gap that `quality/owed.toml` owes under the key conformance builds for the same finding. It prints each owed gap, then their count and the version they are owed since, such as `bite: 2 gaps owed since 0.13.2, listed in quality/owed.toml`. Then it proves the bites the registry holds, as before.
- It stays red on any gap no entry owes. A ledger it cannot read is red only when there is a gap to excuse.
- ADR 0075 amends ADR 0037, which said a finding that another tier 0 or tier 1 gate is red on is never owed. Held to here, that rule kept every upgrade red, the state ADR 0037 was written to end. The owed list still only shrinks: `ratchet-lowered` and the guard on `quality/owed.toml` hold its growth.

## 0.13.1

A defect of the route is fixed, one 0.12.4 and 0.13.0 share, which the first-hour evaluation of 0.13.0 found. When a parked ticket's guard edits sat on a branch whose merge the merge judge leaves to the owner, the route could not see that branch from the default branch, and the owner's answer on the ticket released the whole park, its guard part with it. So the route named `/ratchet:feature` for a ticket still held, and the owner went round the same hold again. Upgrade from 0.13.0 as the README's Upgrading section says: the upgrade moves the pin to 0.13.1, in the binding's pin line and in the workflows that check the plugin out at it, and changes nothing else in the project. From an earlier version, the 0.13.0 notes apply too.

- From the default branch, the route names the owner's merge of a branch the merge judge leaves to the owner. It names such a branch only when it carries its change description under `.scratch/changes/`, no run is attached to it, no other work tree has it checked out, and it is not a `formal/` branch. The step says the judge's first reason and the command that prints every reason. Deleting the branch instead brings back the step that lands the guard edits.
- Each part of a park is released by its own cause, and the route names only the parts still open. An edit of the ticket, such as the owner's answer, releases its questions and its size. The guard part is released when the guard edits it named land, or when the branch holding them merges, and by a ticket edit only for a park recorded with no base commit. A dispute the run filed counts as a guard hold, and the guard paths it covers as its causes. A park that names no kinds, such as one written from a result that was not JSON, is released as before, by an edit of the ticket or by its causes landing.
- `drain.py close` and `split` refuse a `--result` file that holds no JSON object: they exit 2 and write no note. Such a file used to write a hold with no kinds, which held the ticket with nothing to release it.

The route model took its turn first. It gains a branch that waits for the owner's merge and a ticket parked for both questions and guard edits, and five new rules hold. The route of 0.13.0 breaks them, and its shortest break of the rule that no build is named while a hold's cause is unmet is the evaluation's own run, 16 steps.

The first-hour evaluation's sandbox refuses fewer harmless commands, the plugin's own bytecode setting among them. Nothing the plugin ships changes.

## 0.13.0

Upgrade from any version from 0.10.0 on, as the README's Upgrading section says. The upgrade writes most of what is new and records the rest as owed, so it is green when it lands. Three things follow it:

- **Type `/ratchet:fill` next.** Until it lands, no feature and no drain starts. It gives every Markdown file a kind, fills the Comments table and binds its lister, records the comments the project already has, adds a Triggers row for the new `state-machine` kind, and writes the suites table that `tests-changed` reads.
- **Ask an agent to work what the upgrade left owed.** `quality/owed.toml` lists it: the comments gate's bites, the `- Published interface:` line, the `- Incremental:` line, the shared suite report, and the formal verification rows once their Triggers rows exist. Then `upgrade.py --apply` drops what is settled.
- **Read what the upgrade changed in your justfile and merge workflow.** It adds `comments` to the tier 0 gates, `RATCHET_RUN` to the justfile so a run shares one suite, and `--tier1` to `.github/workflows/merge.yml` so a red tier 1 holds merges.

One gate is loosened on purpose: a project that does not declare `library` has `documentation coverage, ratcheted` rewritten to `none: not a library`, since a doc comment outside a library's published interface is now red (ADR 0063).

Comments are red, and the code is the context (ADR 0063).

- A new tier 0 gate, `no prose comments`, allows a comment only where a tool reads it: a line that a kind of the binding's `## Suppressions` matches (`kept` names a directive that silences nothing), or a pinned action's version note. A doc comment is allowed only on a library's published interface.
- The project writes its lister, `just comments-list`, which prints `path<TAB>line<TAB>kind<TAB>text`. The lister is a guard path.
- The comments a project already has are recorded once, by `just comments --record` in the change that first binds the lister, and owed. They follow renames. A comment with no text cannot be recorded, so it is deleted.
- The plugin writes no comment into a project. The ledger's header is gone, recipes copied from the template carry none, and the templates and the catalogue ship comment-free.
- Outside its CI workflows and the eval sample projects, the plugin itself holds no prose comment or docstring. It keeps the docstrings its code prints or checks and the directives tools read. Each constraint a comment stated is now a test seen to fail when it breaks, or a line of an ADR. The workflows' comments go in a later change.

Every document has a kind, and the ones that steer a feature leave with it (ADR 0064).

- The catalogue names a kind for each Markdown file the method writes. Standing kinds stay. Steering kinds (a feature's spec, a local unit and its tickets) expire. The binding's `## Documents` adds the project's own, and conformance is red on a Markdown file of no kind.
- A local unit expires when its last ticket closes and no open ticket names its files. A feature spec expires once its review verdict exists. The feature step and the drain delete it and carry each `## Answers` line, dated, to the brief's `## In the owner's words`.
- The merge judge holds a change that makes a unit expire and leaves it in the tree. `ratchet-lowered` is red on a change that deletes a spec or ticket and drops one of its answers.
- The first drain after the upgrade deletes the units and specs that are already finished.

`/ratchet:prune` deletes what the code already says (ADR 0065).

- `/ratchet:prune comments` works through the owed comments in batches the change-size ceiling allows. It deletes each one, or first encodes the constraint it claims as a test seen red, a type, a lint rule or a decision record.
- `/ratchet:prune pages` cuts what a page of a `pass` kind repeats of the code, once `- Prune after:` merges (10 by default) have landed and the page cites a path that changed after it. `documents.py cited` is red on a cut whose citation is gone.
- The owner is asked nothing. A fresh review agent reads every removal, and its verdict lets the merge judge pass the change. The route offers both, and neither is ever red.
- The merge judge leaves to the owner any change that removes a heading a page's kind keeps, or deletes such a page whole, and any prune pass that touches a page not of a `pass` kind.

Formal verification is asked of the first concurrent code, parser or state machine (ADR 0062).

- Three tier 2 rows, `formal verification of concurrency`, `of untrusted input` and `of state`, and a new code kind, `state-machine`. Each row's proof is a break planted in the code the model mirrors, with the model unchanged, which the check catches.
- The binding's new `## Formal verification` holds `- Model:`, `- Mirrors:` and `- Synced:`. `/ratchet:safeguard` writes the model with `pstack:create-formal-verification-skill`, and the route offers a round of upkeep with `pstack:maintain-formal-verification-skill` when mirrored code moves past `- Synced:`. Upkeep is never red.
- On the upgrade, a row whose kind the project already has is owed at once.

Fuzzing is coverage-guided, and a solver searches the first parser (ADR 0070).

- A bound `fuzzing` row needs a `guarded-crash` bite: a crash reached only through an exact value of four or more bytes that the parser compares against.
- `symbolic checking` is now asked when the first untrusted input arrives, and its bite is `related-fields`. The upgrade moves a `later: code:formal-model` row to the new trigger and owes both bites.

The suite runs once per check (ADR 0071). The binding's `## Shared reports` names the producer, and `report.py` runs it once per run and tree for every gate that reads it. A local `check` runs the suite once, under coverage, where it ran it four times. A local `test` is slower, since it is now instrumented. CI is unchanged.

A finding quotes what it breaks (ADR 0072). A blocker or major from the critic or the reviewer names a record and quotes it, and only a finding whose quote that record holds is owed a fix. The publish check reads the run's result and is red on an owed finding whose quote is not found. An unfound quote goes to `unstated` and starts no fix round, and a fix loop that is not converging stops.

A check runs the test files a change touches (ADR 0073). The binding's `## Tests` gains a suites table, and the new tier 1 gate `tests-changed` runs the test files a change adds or edits through each suite's own recipe. Each role in the pipeline runs it while it works, and the preflight names the gates a ticket's criteria hold.

A red tier 1 on the default branch holds merges, as a red tier 2 does (ADR 0069). Until a later push to the default branch is green, the merge judge leaves every pull request to the owner. A project with more than 100 runs of a workflow no longer reads tier 2 as red.

Every line of the timing record carries the time, the run and the tree, and a feature run states its time, its `check` runs and how many judged a tree already green. A path the `- Local caches:` line names that does not exist is printed and recorded.

The skills say only what the code cannot (ADR 0066). Each sentence of a skill page is an instruction, a reason or a restatement of what a script does, and the restatements are gone. The pipeline's loop stays whole, since other harnesses run it by hand from the page.

Smaller fixes:

- The upgrade puts the plugin's interpreter on the template's inline Python lines, and carries the jobs lines into a justfile older than `ratchet.jobs`.
- The marketplace entry names the HTTPS address, so an update needs no SSH key.
- Gates that each use every core share a schedule group, and the runner names a group whose chain outlasts every gate beside it. An upgraded justfile keeps its groups. Copy `serial1` from the template to take the new one.
- The binding names the mutation tool's incremental mode, and the recipe takes it locally, never in CI or a bite.
- A drain `check` after an interrupted `update` says to run `update` again, and the guard refuses a commit while an update is under way.
- A one-ticket feature run's commit waits for its publish check.
- Five scripts print their whole description under `--help`.

Decided, with no code: the plugin keeps its own runner, and a container pipeline engine is a project's to bind under its own entry points (ADR 0074).

The models took their turns. The drain model obeys the guard's final-check gate, and found the interrupted-update defect fixed above. The route and drain models let a steering unit leave with its last ticket, a shared unit with the last ticket to land, and carry its answers to the brief as records. The pipeline's charts are drawn from today's model.

## 0.12.4

The first tagged release. Upgrade from any version from 0.10.0 on, as the README's Upgrading section says. The first upgrade to a tagged release starts from a red pin line that names the command to run.

Releases are tagged, and a project pins the plugin by its content (ADR 0068).

- The marketplace entry installs the tag, not the default branch's head.
- The binding's pin line holds the release's version, its commit and the id of its tree. Every tier's first line names the plugin copy it runs, and a copy whose files do not hash to the pinned tree is red before any gate runs. Every `just` a tier starts checks again.
- A session records the plugin folder it runs from in `.git/ratchet-plugin`, and the adopted justfile reads it, or `RATCHET_PLUGIN` first. The guard refuses an edit of that file, and the settings step adds a deny rule for it, so an upgraded project gets one settings change. Where a harness keeps earlier versions beside the recorded one, the justfile looks for the pinned copy among them.
- The plugin's scripts, and the guard and session hooks under every harness, run with Python told to ignore its environment variables and the user's site folder. Their compiled files go to a folder only this user can write. Where that folder is not private, nothing is compiled to disk, and each run says so in one line that names the folder, why, the cost and the way out.
- Conformance names, by line, each recipe that calls a plugin script with the bare interpreter, and the upgrade rewrites it. It also names a recipe that uses the plugin's folder where the checked folder cannot reach it, such as a shebang recipe or a `:=` expression, and a `pre-commit` recipe that is not the template's.
- What the check does not hold is recorded as accepted risk: a file changed between the check and the run, a changed `PATH` or a variable the project's own tools read, and a compiled file this user's own process leaves in the private folder. CI runs the plugin from the forge on a fresh runner, so it catches what any of them changes.

On a pull request, the proof that gates can fail proves only the gates the change could affect (ADR 0069, issue #168).

- The proof narrows on what a record declares and never on what it infers from code. A changed fault, a patch a fault names, a row of the Gates table, a file a fault edits, and a tool-config path under a bullet of the binding's new `## What each gate reads` section each name their gates.
- Anything no record assigns proves every gate: every path in the `gate-commands`, `gate-tools`, `fitness` or `formal` groups, the justfile included; a change to the registry's `setup` or `include`; a file under `quality/bites/` that no fault names; any `.gitignore` or `.gitattributes`; the plugin pin; a tool-config path no bullet names; and a binding change outside its gate rows.
- A change that touches no path that defines a gate and no file a fault edits proves nothing, as before. The full proof runs after the merge and finds a product change that defeats a fault.
- The pull request's proof is held to its own ceiling, `bite`, where one is recorded and never above the full proof's; else to the full proof's, `bite-all`; else to its tier's. Record `bite-all` after the upgrade: until then the pull request's proof is held to the tier 1 ceiling, and the full proof to the tier 2 ceiling where one is recorded, else to none. Conformance asks for the key and says how long the last timed full proof took.

The drain refuses a commit made before its final check (issue #206). In a queue work tree whose start has not passed `drain.py check <ticket> --final`, the guard refuses `git commit`, `am`, `cherry-pick` and `revert`, and names that step. A commit that lands before the final check still parks the ticket, and the line now names both causes: a role committed, or the orchestrator committed before the final check. A one-ticket run of `/ratchet:feature`, which has no drain, names its own check instead.

Records are found by their content, not by a branch's name (issue #191). The route names any unmerged branch that holds only records, whatever it is called, and the merge deletes such a branch once it is merged. When the upgrade drops stale owed entries, it keeps every other byte of `quality/owed.toml`.

Faster:

- An upgrade tries each of conformance's fixes once per file content, and lists the repository's files about a third as often as it did.

Decisions recorded, with their code still to come: fuzzing is coverage-guided and a solver searches the first parser (ADR 0070); a check runs the suite once, and every gate that reads it still runs alone (ADR 0071).

The models took one more turn each. The route model defines a waiting records branch by what it holds, and its walk leaves records on branches of either kind of name. The drain model says where a commit in a queue work tree is refused, and its walk asks the real guard at every state.

## 0.12.3

A defect of 0.12.2 is fixed. Under 0.12.2, the proof that gates can fail ended a slow gate's runs early, so its faults read `TIMED OUT` and tier 1 was red on any change to a path that defines a gate, the upgrade to 0.12.2 included. If you saw that, upgrade: nothing in the project needs to change, and the next proof is judged under the new limit. Upgrade from any version from 0.10.0 on. Run the upgrade as the README's Upgrading section says: until installs come from a tagged release, from a clone at the commit this version was published at.

- 0.12.2 ended one run of a gate, in the proof that gates can fail, after the gate's own time ceiling, else its tier's (issue #193). Those ceilings bound warm runs in the project's work tree, and a proof's run is in a fresh copy with no cache, so a slow gate was ended early and its fault read `TIMED OUT`. A run's limit is now `--limit` where given, else `bite-run` under `[ceilings.seconds]` in `quality/thresholds.toml`, else 900 seconds, and no gate's or tier's ceiling is read for it. The limit only ends a run that hangs, and the proof's first line says which of the three it is.

The upgrade keeps a project's own words (issue #188). Where a project had written rules of its own on a companion line of `AGENTS.md`, making the line the plugin's name alone used to leave deleting them as the shortest way to green. The upgrade now moves each such item whole, wrapped lines and nested bullets with it, word for word to the section `## Moved by the Ratchet upgrade` at the end of the same file. The finding says the text moves and is not deleted, and the upgrade's report lists what it moved. Read that section after the upgrade, move what still applies, and delete it.

The models took two more turns, each ahead of the script change it describes. The drain model has the check without `--final`: a role's commit after it never lands, and `land` names the final check as the way on. The route model has a conjecture gone stale: the real route still names a build for a ticket whose criteria changed after its conjecture was written, and a strict expected failure pins that until the route and the preflight read the digest.

## 0.12.2

Two defects of published versions are fixed, both in the proof that gates can fail. Upgrade from any version from 0.10.0 on. Run the upgrade as the README's Upgrading section says: until installs come from a tagged release, from a clone at the commit this version was published at.

- 0.12.0 and 0.12.1 could delete or overwrite a file in the real work tree while proving that a gate can fail (issue #172). Restoring the scratch copy between runs let git check a path for a link and then delete or write it by path, so a process that `setup` left running could swap a directory of the copy for a link to the real tree in between, and git would remove or write the real file. Restoring now only lists with git, and removes and writes every file through descriptors pinned to the copy; a link is unlinked and never followed. One window remains: a process that `setup` left running and that swaps the copy's `.git` for a link could still make git write the real repository (issue #175).
- From 0.10.0 up to 0.12.1, restoring the scratch copy trusted file timestamps. A gate or a process that `setup` left running, if it rewrote a tracked file in place with content of the same length and put its modification time back, left that content in the copy. The next runs of that gate were then judged on a tree the repository does not hold. Usually this shows as `RED BEFORE THE FAULT` or `NOT PROVEN` on a later bite, or a later bite is reported as not biting when its fault alone would. In the rare worst case, where the gate is red only with the leftover and the fault together, a later bite reads `bites` when its own fault alone would not make the gate red. Restoring now compares every file's content with the snapshot.

The proof that gates can fail says how long each fault took (issue #168). Each verdict line ends with the wall time of its runs and the lane they ran in. A run that passes its time limit is ended and reads `TIMED OUT`: the limit is the gate's own ceiling, else its tier's, else 900 seconds, and the proof's first line names it. `TIMED OUT` covers only that limit; a tool that times out inside a gate still reads by its exit code. A red proof prints the machine's load and core count at its start and end, and a red verdict that took more than twice its gate's fastest green run says so. A green tier that used 75 percent or more of its time ceiling prints a warning. Nothing here makes the proof faster: proving only the gates a change could affect is planned (issue #168).

The drain runs the publish check (ADR 0060). `open`, `update`, `check` and `land` each check that no pipeline role committed, pushed or opened a pull request during its run. `check --final` marks the recorded start as passed, and `land` refuses a ticket whose start is absent or unmarked. A rebase that drops a commit the base already holds is not publishing: each dropped commit must have a twin of its own on the base, with the same message and author date. A single-ticket run of `/ratchet:feature` checks the same after each pipeline run, and stops with the run stashed when a role published.

The pipeline's review:

- A guard path that an open dispute names is no finding (ADR 0067). A gate tightened in the same change as its code can now reach approve.
- A criterion of the ticket that the change does not meet is a major finding on the spec axis.

The `Flag:` line is asked before deployment (ADR 0061). The feature preflight asks it of every declared type, whatever the life events, and the route prints an `also:` line for each switch past its removal date.

Companion plugins are named, never restated (ADR 0060). A companion line in `AGENTS.md` is the plugin's name alone, read from the plugin's own marketplace entry. The route names words for the session and never a companion's command. The guard's refusals of a force-push and of an amend of a pushed commit name Ratchet's own step as the way out. The upgrade rewrites only the plugin's companion lines.

Conformance holds every workflow step and permission to a marker of its shape, so a template fix now reaches an adopted project (issue #166). An adopted project can see up to nine new findings on its first run after the upgrade, each with its fix.

The settings step writes a harness-level deny rule for the guard's event log, beside the guard's own refusal. The rule reaches the main checkout; in a linked work tree the hook alone guards the log.

`/ratchet:conjecture` writes the size alone on a ticket whose conjecture is current but has no `## Size`, and writes a ticket whose size passes a ceiling instead of stopping: `/ratchet:feature` splits it by size before it builds (ADR 0046).

The route model took one more turn: the `Flag:` line is settled in it, a spec's line is read as the preflight reads it, and 18 of its 20 rules hold on the real route. The two that break are pinned to an adoption that stopped after its pin, which the route still tells to build.

Decisions recorded, with their code still to come: installs come only from a tagged release, and a project's local gates run only a copy of the plugin whose content is the pinned release's (ADR 0068).

## 0.12.1

A ticket that waits on a split ticket now waits on its parts (ADR 0046). The drain used to refuse it for good while the split ticket stayed open, and started it early when the owner closed the split ticket by hand. One reader, `preflight.blockers()`, now reads a split blocker as its parts, whether it is open or closed, for the drain and for the one-ticket preflight. The drain model found both breaks before the fix was written.

The guard keeps a log (ADR 0060). Each tool call it denies or asks about appends one line to `ratchet-guard-events.jsonl` in the repository's git common directory, shared by every work tree and never shown by `git status`. The guard's answer is written first and never waits on the log. The log is a guard path of its own.

`/ratchet:conjecture` notices criteria that changed after the conjecture was written. `## Conjecture` ends with a `- Criteria:` line that holds a digest of the acceptance criteria. When the digest no longer matches, the skill drafts the conjecture again, keeps every answer, asks only the forks the change opened and shows what moved. The route and the preflight do not read the digest yet.

The first parts of the publish check are in, and nothing calls them yet (ADR 0060). `scripts/publish_check.py` says whether a pipeline role committed, pushed or opened a pull request during its run, and the feature preflight records the start state the check reads. `scripts/comments.py` judges the comment records a project's lister prints, for the zero-comments rule, and is not wired to a gate.

Gates and proofs:

- The graceful-stop proof no longer races its own stop signal, and `check` shares the machine's cores with other runs.
- A gate that needs a port picks one below the range the system hands out to outgoing connections, so a busy machine no longer takes it first.
- The jobs cap reads git's `ratchet.jobs` setting after `RATCHET_JOBS`.
- A red conformance finding prints what it asks next under it.
- CI cache keys carry the run, so a cache saves again after its first save. Conformance asks an adopted project for the same change and writes the fix.
- The merge job closes the issues that a pull request it merges says it closes.

The pipeline grades from one severity list. The critic and the reviewer both cite `SEVERITY` in `workflows/pipeline.js`. The critic is stricter for it: a secret or a personal identifier in a span attribute or log field is a blocker, and behaviour shipped on with no flag is a major finding.

The models took six more turns, each ahead of the script change it describes: a pipeline role that publishes unseen, the drain's split step and its publish check, the safeguard that binds a row and adds an instance, and the route's `Flag:` line before deployment. Where a script lags its record, a strict expected failure pins the gap and turns red when the script is fixed.

Decisions recorded, with their scripts still to come: formal verification of the first risky code of each kind (ADR 0062), the zero-comments rule (ADRs 0063 to 0066), and installs that come only from a tagged release (ADR 0068). ADR 0059 says a stack that compiles builds once and reuses its cache.

The agent-facing pages under `skills/` and the harness pages are rewritten for the agents that read them. Intent and pinned phrases are unchanged.

## 0.12.0

Version 0.11.1 was an interim cut of this release, published so that an adopted project could pin it while the evaluation runs went on. It has no entry of its own: everything in it is listed here.

The plugin's state machines are written down as models, and the real code is held to them. The route, one pipeline run, the queue drain and the merge, the safeguard a project owes, and the threshold ratchet each have a model under `hooks/tests`: every state it can reach, and the rules each state and step must keep. The tests prove every rule on every state, and play the real scripts against the model, so a change that breaks a rule is red. Each model has a page with its charts under `docs/model`: `route.md`, `pipeline.md`, `drain.md`, `safeguard.md` and `ratchet.md`. Most of the fixes below were found this way.

The queue drain finishes what a killed or concurrent command left, and no longer lands a held ticket or loses track of a merge (ADR 0023).

- `land` refuses a ticket the drain holds. A merge is recorded once: `close` of a merged ticket is refused.
- A rerun after a kill finishes the step. `land` finishes the discard it was cut off in, `update` keeps its rebasing mark until the outdated verdict record is gone, and a refusal is counted once. `update`, `report` and `clean` record a merge that no note says, and `update` no longer rebases a branch that already landed.
- `update` making a work tree again counts against the cap, `split` takes the drain lock, and `open` keeps a parked note the report has not listed yet.
- A landing holds a lock of its own until it ends. `report`, `clean` and `clean --all`, from any drain, leave that ticket's note and work tree alone while it runs, and say so.
- A `report` ends only its own drain's lease. `clean --all` is refused while a program runs in another drain's work tree, whether a lease is held or not.
- A fast-forward cut off half-way is put back before any drain command reads a ticket, so a ticket parked meanwhile is held on its own text. While a git command still runs in that work tree, every drain command is refused and says to run it again.
- `merge.py` removes an empty scratch directory a killed run left, once it has stood a minute.
- A second `land` of a ticket is refused while its landing is still running, and says to run it again once that one ends. It went on with no lock, and could record the merge and remove the work tree under the landing that was alive.
- `clean --all` leaves the work tree and the note of a live landing whose earlier close was cut off before it removed the tree.
- `update`, `close` and `split` of a ticket refuse with exit 3 and change nothing while that ticket's landing runs. Before, a ticket parked during its merge could be merged without the owner.
- A `--take-over` of a drain that is still alive is the owner's call. A landing that drain runs keeps its work tree while it runs, and the next `clean --all` takes it once the landing has ended.
- The drain sees a landing while its `land` or the merge it started is alive. Each `land` holds a private lock the merge probes, and `merge.py` holds its own lock for its whole run, so a `land` killed alone no longer lets ticket commands, `clean` or a second `land` act under a live merge. `merge.py` never removes or creates the file `RATCHET_LANDING` names, and it refuses one outside the repository's git directory (ADR 0058).

A gate's proof can no longer write into the real repository through a link. A setup left running could swap a directory of the scratch copy for a link into the real tree; the snapshot then held the link, and each restore wrote it back. `bite` now refuses any link that setup made or changed whose end lies outside the copy, and names it. It judges the link by its text in the snapshot, through every link on the way, not by the copy as it stands, and refuses a ring of links. A link the commit already holds is the repository's own and stays.

A project that is not yet depended-on gets one fix pass on a review blocker: a fresh fix agent and a second review, keyed on the review's own blockers whatever its verdict (ADR 0056). A lost ticket promise still parks the ticket. Such a run spawns at most nine agents, not seven.

The change size is read after each fix round and after a rejudge's reconcile, not only after the spec and the build (ADR 0055). A round that takes product code over its ceiling stops the run as too large, so the drain splits the ticket instead of parking it on a red check. A pipeline run that errors is resumed once, then closed to be tried again; after three such closes in a row the ticket is held, and the reason says the run errored each time. A guard hold written before the drain recorded its base commit is released by a change to the ticket, and the route names that step.

The README is rewritten for a solo builder. It opens on the thesis, then a quick start, the day to day, what the method costs and how it works. The table of shipped gates moves to `docs/gates.md` and the map of the plugin to `docs/layout.md`. It says that contributions are not accepted yet. The time adoption takes is stated as measured, in the README and in the adopt skill, in place of the estimate of about 25 minutes: 35 and 42 minutes on empty repositories where the language's tools were quick to install and run, 81 minutes where adoption first installed them, and still unfinished after 87 minutes where they were slowest to set up.

The last stack knowledge leaves the plugin's code and pages for the binding (ADR 0050).

- The signs of `deployed` and `irreplaceable-data` are the binding's `## Life event signs` table; the pins gate reads the files that name an image from `## Image pins`; the coverage gate's exclusions are the Suppressions kinds that silence its question; the prose gate scans the comments of every tracked text file, with no extension list.
- The mutation gate reads one format, one JSON line per mutant (`--tool NAME --mutants FILE`). Its readers of two tools' reports are gone; the project's mutation recipe converts its tool's report. A recipe that still passes a report is a `conformance` finding.
- An upgrade owes each missing section (ADR 0037) and the agent fills them in one step, `/ratchet:fill`, which the route names right after the upgrade and which asks the owner nothing. The feature preflight and `drain.py open` refuse to start while such an item is owed, and name the step. Until it is done the route proposes no such event, the pins gate reads no image file and the coverage gate searches no exclusion, and each says so.

The architecture and the tools are asked at adoption, recorded and declared (ADR 0049). The adopting agent drafts two or three whole systems (what it is written in, where it runs, where its data is kept, how its parts talk, its parts, its trade-offs and what changing it later costs), with the tools that would check each, and the owner picks in the same round as the product questions, recommendation first; "you decide" takes the recommendation and the record says so. A repository with code is offered "keep what is here" first, and a rewrite never by default.

- The choice is a decision record with `## Decision` and its `- Chosen by:` line, at least two alternatives under `## Considered options`, `## Reversal cost` and `## Refutation criterion`. The binding's new `## Architecture` section names it and declares the parts, `| Part | Path | May depend on |`, which replaces the `## Layers` section of `AGENTS.md`.
- `conformance` is red on a missing record, fewer than two alternatives, no reversal cost or refuter, no `- Chosen by:`, no declared part, or a part that depends on one the table lacks. It reads structure only.
- An adopted repository gets the template's section from the upgrade, and the rest is owed (ADR 0037). While it is owed the route names the new `/ratchet:architecture`, which also revisits the choice later. When a safeguard is owed too, the route names the safeguard first and its `then:` names `/ratchet:architecture`.
- Init no longer assumes the stack, and `/ratchet:safeguard` takes the tool the record names for a concept. Everything else of ADR 0034 stands.

No shipped page, template, prompt, script or hook names a stack tool beyond a residue that says why, file by file (ADR 0042). The speed paragraphs of `tiers.md`, the docstrings, the skills' examples and the CI templates' cache keys now say the concept, and the cache key hashes `quality/snapshots/` instead of a package manifest. A test searches every shipped file for tool, language, framework and host names and is red on a new one, and on a residue entry that no longer matches.

The architecture is reviewed again when the project's shape changes (ADR 0052). The catalogue's new `[architecture]` table names the triggers that reopen it: the first stored format, listener, outbound call, user interface, scheduled work, access control or concurrency, and the life events `deployed`, `irreplaceable-data` and `depended-on`. When one fires an architecture review is owed beside any rows, and owed the same way: the arrival is free and noted, and a later change that adds another instance of the kind is red until a decision record at the merge base names the trigger on a `- Architecture review:` line, with `- Outcome: holds` or `changes`, `- Decided:`, a decision, a refutation criterion, and two or more options when it changes the architecture. A declared event owes a review and is never red.

- `/ratchet:architecture` does the review: it re-reads the architecture decision and the declared layers against the code, records that the decision holds (an assumption the hand-over states), or asks the owner one question with two or three options and their reversal cost, records the answer as a superseding decision and updates the layers so the gates hold. The route names it before `/ratchet:safeguard`; the drain holds a ticket red for an owed review until the review lands.
- Two kinds join the catalogue, `scheduled-work` and `access-control`, and every Triggers table needs a row for each kind that reopens the architecture, whatever the types. An existing repository owes the missing rows through the upgrade.
- The review is asked by the new Gates row `architecture reviewed when its shape changes`, bound to `scripts/triggers.py`; `upgrade.py --apply` adds it. What a repository held when that row was first bound counts as reviewed, so no adopted repository turns red for what it already had.
- A decision record settles the review only when it landed after the kind first arrived on the default branch. A record written ahead of the code settles nothing, so the instances that follow the arrival are still reviewed.

The spec decides where the change goes, and the review judges it against the architecture (ADR 0051). The spec's Design section ties the placement to the architecture record and the parts it declares, names each seam it adds or changes and why, and says what it rejected. The review gains a design axis: crossing a declared part's boundary is a blocker, a dependency the architecture rules out is major, and a shallow wrapper or a placement the spec does not explain is minor. A change to the architecture itself, such as a new kind of storage or a new process boundary, is a question for the owner, recommendation first.

A drain whose processes are all gone no longer blocks the next `clean --all`. The lease judged a drain alive by any process of its chain that was still running, including the service manager above every session; it now counts only a process below where the chains part, or a program running from a queue work tree, and the two-hour record of commands is gone.

A ticket that is too large is split by the agent, not handed back to the owner (ADR 0046). A part names its ticket (`Split from:`) and inherits the agent-ready label while that ticket carries it on the default branch or the tracker, one level only. A deterministic check holds the scope: each promise (`- [ ]` line) of a part appears in the parent verbatim and the parts carry every promise exactly once; a refusal names the line. `drain.py split --plan` files the parts in order, closes the parent as `split` with its text untouched, and keeps draining.

A part of a split no longer carries the size its parent was too large for. Copied into each part, the parent's `## Size` stopped every part at its preflight, and a part is never split again, so every part was parked as too large. A part now states no size, and the spec stage estimates it.

On a forge, a ticket waiting only on `behind` or `gates` is retried by the drain again, not held for the owner. The judge's pull request comment lists each reason as "- `code`: text", and the drain read the list marker as part of the code.

The first-hour eval reads what the plugin prints today. Its gate parser read only an older wording of the runner's lines, so a run's waiting and not applicable gates were missing from its numbers. Its reducer counted the guard's asks as the harness's own permission prompts. Its scripted owner took only the first command of a merge's `next:` line and skipped the deep check after it. `reduce` now also parses each pasted command's gate run again from the output saved in `logs/`, so a run recorded before the fix reduces to the right numbers, and each reader has a test that runs the real printer into it.

The first-hour eval builds its matrix table from runs already recorded. `run.py table <run dir>...` reads each run's `metrics.json` as it is and prints one row a run, and with `--dir` writes `matrix.md` and `matrix.json`; it launches and reduces nothing, and refuses a run it cannot name and two runs of one persona. The table gains a `Harness` column, the commit of the eval code that drove each run, read from the run's own record. Its "Min to first feature merge" column, and `minutes.to_first_feature_merge` behind it, now take the first merge of a branch named `feature/`, the name the feature step gives the branch it builds. They took the first merge that was not the adoption's or init's, so a spec's merge counted as the first feature; a run recorded before this shows the old value until its event log is reduced again.

The change-size ceiling counts product code, not tests (ADR 0045). Tests were 85% of the lines counted on recent changes, so the ceiling mostly limited them. `[ceilings.change]` is now `product_files = 25`, `product_lines = 1000` and a loose `test_lines = 3000` that only stops a runaway, and the early stops follow: product code has no margin for what is still to come, tests keep two thirds of their ceiling while the critic runs.

- Which paths are tests is the binding's `## Test paths` section, written at adoption by the project's agent: the plugin names no stack. Until it is filled every changed line counts as product, as before, and conformance names the missing section.
- An existing repository's `files` and `lines` become `product_files` and `product_lines` at the same values, by `upgrade.py --apply`; the lowered gate reads the move and refuses a higher value. `test_lines` is new, and the one loosening, which the upgrade says plainly.

The change that brings the first of a kind of code is free however many files it touches, and only once (ADR 0030, ADR 0048). The free arrival was bounded to one file, so a first feature that brought its server, its page and its store together was red. The change-size ceiling now bounds what one change brings. A kind the default branch ever held is returning, not arriving: removing every instance and adding them back is red while its rows are owed.

A `Relaxes:` record loosens a threshold only in the change that adds it (ADR 0047). It was honoured from every decision record in the tree, for good. Its values must now equal the merge base's and the head's, and a key removed and then written back looser is judged against the value it last held.

The drain's recovery reads a kill inside one file's write, and tells two drains under one process apart (ADR 0023). A fast-forward killed while git wrote a file puts that part-written file back, and keeps only what the owner had changed or left untracked before it began. `clean --all` prints the drain's token, and the drain's later commands stamp its lease, so a second drain started under the same long-lived process is refused while the first is active.

The plugin names no language, package manager or stack tool in its gates, and the binding holds each stack fact (ADR 0042, ADR 0043, ADR 0044).

- Three binding sections carry what the gates used to list: `## Install` (whether an install comes first, its lockfile and the recipes that need it), `## Dependencies` (manifest and lockfile globs, accepted registries, and a `just dependencies <dir>` entry point that prints records the plugin compares) and `## Suppressions` (the directive kinds the bound tools read). `conformance` is red when a needed row is missing or malformed, and when a manifest or lockfile the section declares is in no `guards/manifest.toml` group.
- The merge base's entry point and table judge a change, so a change cannot loosen its own judge. The upgrade writes a section only from what the tree states and owes the rest.
- Supersedes ADR 0039 and ADR 0011 in part.

The queue drain and the merge no longer lose work, collide or stop half-way (ADR 0023).

- A work tree is removed only once its uncommitted work is a stash. A stale `index.lock`, a merge left unfinished or a damaged index kept the stash from being made, and the tree was removed anyway; now it stays, nothing running from it is ended, and the note and the command say so.
- One drain runs on a repository at a time. `clean --all` is refused while a process of another drain is alive, every command that changes a work tree runs under a lock the kernel frees when its holder dies, and a built ticket still in its work tree counts against the cap.
- A run killed part-way finishes when it is run again. `update` abandons a rebase it left and starts over, `land` records a merge that landed and puts back what a killed `merge.py` left (its scratch work tree, a fast-forward cut off half-way), and `clean` records a merge no note said.
- A built branch that another landing left behind is rebased and judged again before it lands, so no verdict on a tree no review saw lands. A hold outranks built: a ticket parked after it had commits stays held. A ticket behind a held blocker is refused with the blocker and its reason.

The guards hold whatever the default branch is called (ADR 0041). In a repository with no remote and a default branch named neither `main` nor `master`, every path guard was off. When no remote or fixed name settles it, the default branch is now the one the main work tree has checked out, and every rule that compares with the default branch reads it.

A ticket that fits the change-size ceiling is no longer parked as too large before the critic exists (ADR 0040). The margins are now those of ADR 0045 above: none for product code, and two thirds of the test ceiling while the critic runs.

The route no longer loops a non-engineer on a parked ticket or a half-finished adoption. It reads the drain's note of why a ticket is held and names the step that releases that kind of hold (a size block names the split, never a bare `/ratchet:feature`), and a binding with no plugin pin names `/ratchet:adopt` to resume, ahead of the hooks install. A held ticket or a blocked run is released only by a change to the ticket, by the cause its run recorded landing (the guard edits, a dispute), or, for a safeguard hold, by binding the safeguard. An unrelated change on the default branch no longer offers the same build again.

- After `just merge` of the checked-out branch, the checkout is left on the default branch. For a branch the default branch already holds, the route names `git switch <default>`, not the same merge again.

An adopted project whose tools need an install merges through `just merge` with nothing installed by hand (ADR 0039, ADR 0043).

- The template `justfile` has an `install` recipe. Where the binding's `## Install` section says the stack needs one, the recipe installs exactly what the lockfile it names says, every recipe the section lists depends on it, and each tier runs it after `plugin-pin`, so a fresh checkout works as CI does.
- `conformance` is red when the justfile does not do what the section says, and those findings are never owed. `upgrade.py --apply` writes the section from the justfile's own `install` recipe where it can.
- Step 12 of `/ratchet:adopt` rehearses in a fresh worktree with no setup by hand, where the merge runs.

An upgrade is one command, and what it cannot settle is owed, not red (ADR 0029, ADR 0037).

- `upgrade.py --apply` moves the pin and makes every edit that needs no judgement. Each edit counts only when the check that raised it no longer does on the edited tree, and every conformance finding says who fixes it: `auto`, `agent` or `owner`. It refuses, and writes nothing, when a file it would write is ignored by git, leads out of the repository through a link, lies in a submodule or lands under `guards/`.
- What it leaves is written to `quality/owed.toml`, one entry per finding. `conformance` counts the owed findings, stays green and names the checks that do not run until they are fixed, and `/ratchet:next` relays the list.
- Between upgrades the list only shrinks. A new or changed entry is red unless the same change moves the pin to a newer version and the merge base was red on that finding. A change that only drops entries passes the merge judge without the owner.
- The upgrade asks the owner nothing. Each call that is the owner's keeps a default that loosens nothing, stated in plain words, and the upgrade never writes `- Life events: none`.
- An upgrade no longer reports nothing red for a mutation recipe from before ADR 0050 that hands the output of `mutation_survivors.py --changed` to its tool unfiltered. That list now holds every changed file, so the recipe failed on the first change with no code in it. `conformance` names such a recipe red, never owed, and reads a recipe that starts with a shebang as one script.
- The sections an upgrade adds are written with their tables padded, so a project whose format check pads tables is not red right after the upgrade.

Records land without the owner, and so does the adoption (ADR 0031). The merge judge asks no verdict of a change made only of records: a ticket, a spec, a change description, a glossary addition or an ADR. The owner still merges a ticket change that gives the agent-ready label, takes another's number or closes a ticket, any change to a labelled ticket or the spec it inherits from, and any ADR. `AGENTS.md`, `CLAUDE.md` and the other agent-instruction files stay the owner's at any depth. `just merge --records` lands the records a skill left on the default branch through a branch of their own, and the route never tells an agent to commit on the default branch. The adoption is judged by the manifest it brings, which must guard at least what the template does.

- A ticket edit that changes only its links is the agent's to merge, when each changed link names the same file and the preflight reads the ticket the same; otherwise it is the owner's (ADR 0057). The preflight's `Parent:` line reads a `.md` path before a bare number.

An agent changes a guard path on a branch without a prompt, and the owner decides at the merge (ADR 0033). The merge judge already sends every guard path change to the owner with its reasons. In the owner's replayed sessions this took the prompts from 173 to 39.

- Two kinds of file act the moment they are written, so the hook asks before each write of one, on every branch: a CI workflow, and an agent-instruction file at any depth.
- On the default branch a guard path change is denied, and the message says to make it on a branch. A locked group (settings, hooks, local git, the plugins) is denied on every branch. Every deny ends in its way out.
- `guards/**` has a `manifest` group of its own, and `.claude/rules/**` moves to `decisions`. `.claude/settings.json` holds the same fixed `deny` list in every repository.

Only product questions reach the owner (ADR 0034). Init and adoption ask only what decides what becomes of the user's things, who may see or do them, or what they can do at all, all in one message with a recommended answer each. Every other choice is listed under **Assumed**, with what changing it later costs. `/ratchet:safeguard` asks nothing.

- The `interactive` modes of `/ratchet:init` and `/ratchet:adopt` are gone: type a preference after the command. A preference never turns a check off, lowers a bar or declares a life event.
- `/ratchet:conjecture` shows what each thing the owner said became, asks each choice their words leave open, and corrects a spec that contradicts them.
- `skills/method/questions.toml` lists every question a skill may ask, and a test is red on any other. ADR 0049 later made the architecture and its tools an adoption question.

Before anything is built, a check reads the spec against the ticket (ADR 0036). A plan that leaves out something the ticket promised, or leaves a field's empty, too long or harmful input undecided, is repaired. What it still leaves out is built as the ticket says, and an input still open is built the safe way; the pull request lists both in plain words for the owner to overrule. The check asks the owner nothing. It adds one agent to every run, and two when it finds a gap.

A new acceptance harness, `scripts/acceptance.py`, for a tester to stand behind (ADR 0035). `up` boots the work tree as it is behind a proxy that logs every request and gives the tester one address. `check` holds the tester's record to that log, so a pass cites a request the harness saw. `replay` runs the record's kept checks again, and with `--control` against a product that does nothing, where each must fail. `summary` writes what the owner reads. It is not a gate: the tester role that uses it is still to come. `docs/acceptance.md` is the reference.

Adoption provisions what the first slice needs, and rehearses it (ADR 0032). `/ratchet:adopt` installs a test runner, and a property-testing library where the runner has none, and names them in the binding's new `## Tests` section. It writes every config its stack rules promise, fills `boot`, `ready` and `service` for every type that boots, and ships a live change-size ceiling. The new `just start` runs the product. `/ratchet:safeguard` no longer installs a test runner that adoption provisioned.

A gate's proof is harder to fool, and the summary says what ran (ADR 0020).

- Every run of a gate starts from the copy as restoring leaves it, and each bite is judged against a green run of its own. A gate red again with no fault after a bite leaves that bite `NOT PROVEN`. A fault is planted only in a file git sees in the snapshot, never through a link, in `.git` or in a submodule.
- A new fault kind, `replace = { path, old, new }`, changes the one place an exact text stands in a file. It keeps applying when the lines around it change, where a context patch broke on an unrelated edit beside it. Text found nowhere or twice is `THE FAULT WAS NOT PLANTED`, which is red.
- A gate whose whole output is one `later:` or `none:` line judged nothing, and says so. The last line counts what ran and what waits, as in `parallel: green (26 ran, 39 not run yet)`, where it read as every gate green.
- An interrupt stops `project_bite.py` within a fraction of a second, and the scratch copies are removed once every lane has stopped.

The guard no longer asks about a write that a `cd` did not cause, and reads more of the shell as the shell does.

- A `cd` inside a subshell, in a pipeline stage before the last or in a background job no longer moves the commands after it, on a line the guard models in full. On a line with a heredoc, a `case`, a quote left open, or a command that may move the shell where the line does not show it (`eval`, `source`, an alias, a function, a trap), every `cd` stays in force. A quote or substitution left open asks.
- The guard reads one operator at a time, a heredoc delimiter as a full word, and `${ cmd; }` as a command that runs first, so lines that once hid a write are judged. A command that runs another in a directory it names, such as `env -C` or `sudo -D`, is judged in that directory.
- The ask after a move the guard cannot follow names the path, says it is the owner's, and says what approving and denying each do.
- The agent-ready label is asked about only on a ticket file, so a spec or a change description that names it no longer asks.

The graceful-stop check is no longer red on a service that drains correctly.

- `with_service.py --graceful` holds a copy of each listener of the service from just before the stop signal. A connection still waiting in the accept queue, which the service never took, is named in `RATCHET_STOPPING` and not counted. Every other reset after the signal is a dropped request, and red, whenever its request started. This needs Linux 5.6 or later; on a port the gate cannot hold, the smoke judges as before and names the port and the reason.
- **Breaking:** `--signal-after` counts from when the command creates `RATCHET_SENDING`, not from its start. A `--graceful` command must create that path within `--timeout`, as `load_smoke.py --until-stopped` does, or the check is red.

Smaller fixes.

- `telemetry_sink.py` stops its command at once on an interrupt. The signal could reach its receiver thread, and the command then ran to its end.
- The settings check no longer fails when the owner denies a rule the plugin writes as an ask, and regeneration writes such a rule back once.
- With `--over report`, `budget.py` raises a run over its ceiling as a warning annotation, as well as printing it.
- `conformance` and the upgrade read each justfile once, so an upgrade plan is several times faster.
- `/ratchet:feature` starts the pipeline workflow by its name. On a fresh install the harness refused the script path the skill gave, because the session had not read that file; the path stays as the fallback for a harness that lists no workflow by name.
- The binding template's Install sentence writes its example in a double-backtick span, so a markdown formatter no longer rewrites the sentence and drops its spaces.

## 0.11.0

A safeguard arrives with the first thing it guards, and the first one is free (ADR 0028). The method is for hobby and solo projects first, and it must never stop the owner in the middle of an idea. Telemetry, flags, security, load and the new reliability questions are no longer asked of every repository from the first commit. Each question carries a trigger, and is asked once that trigger fires.

### When a question is asked

- Every question in `skills/method/application-types.toml` carries a trigger. `always` is the floor: format, lint, strict types, secrets, commit subjects, the guards, the method's own gates and the tests that exist, asked from the first commit. `code:<kind>` is asked at the first instance of a kind of code: an entry point, an outbound call, a listener, a configuration read, a stored format, a user interface and the other kinds the catalogue lists. `life:<event>` is asked once the owner declares `deployed`, `irreplaceable-data` or `depended-on` on the binding's new `- Life events:` line.
- A row whose trigger has not fired is bound `later: <trigger>` and judges nothing. A row is bound only after its trigger has fired, so "a gate with nothing to run is red" now reads "a gate once asked is red with nothing to run".
- The first one is free. The change that brings the first file of a kind is never red for it (however many instances that file holds; instances in two files are red), and names the rows it made owed. A later change that adds another instance while a row is still owed is red. A new tier 1 gate, `scripts/triggers.py`, counts instances at the merge base and at head by the binding's new `## Triggers` table.
- `/ratchet:safeguard` binds an owed row: an agent chooses the tool, writes the recipe and the fault, and binds the row in a change of its own. The route names it before the next feature. It proposes a life event when it sees a sign of one, and declaring it stays the owner's.
- Adoption no longer builds a walking skeleton. It binds the floor and marks every other row with its trigger.
- `skills/method/tiers.md` replaces "Operable from the first commit" with a Triggers section: every question with its tier and its trigger, grouped, and why each group waits for its trigger. Commitment 11 is now "Operable by the time it matters".

### The route, `/ratchet:safeguard` and adoption

- `/ratchet:safeguard` binds every row `triggers.py --json` says is owed. It proposes a current tool per row and asks one question for all of them, writes each recipe in place of its `later:` body, shows each gate bite with `just bite-one`, records the tools in a new ADR, and opens one change, `chore(method): safeguard <what>`. `/ratchet:safeguard <event>` declares the life event first.
- The route names `/ratchet:safeguard` and what is owed after anything that stops work outright and before the records and the tickets. The `why:` line ends with the step it would otherwise name, so the owner can carry on: the first file that brings the kind is free.
- A sign of an undeclared life event (a `signs` glob of the catalogue) is an `also:` line naming the sign and the event's meaning. `route.py --decline <event>` records the signs seen in `.ratchet/events.tsv`; the line comes back only for a new sign.
- `triggers.py --count` prints what each Triggers row finds, so a pattern is proved on the tree before the gate trusts it.
- Adoption writes the Triggers table, binds the floor and the rows already owed, and writes every other row `later: <trigger>` with a recipe that echoes it. Dialog 1 asks the life events, `none` by default.
- The drain counts four agents a ticket before `depended-on` (`6N - 2`) and nine after (`11N - 2`). A run red on the `triggers` gate is parked with a reason that names `/ratchet:safeguard`, and held only while that kind is owed.
- The template's `graceful-stop` runs `load_smoke.py --until-stopped` inside `with_service.py --graceful`, and `prod-probe` runs `load_smoke.py --ready` against the live deployment. `rollback`'s comment names its trigger, `life:deployed`.

### Seven reliability questions

- `rolls back safely` (`life:deployed`, tier 1): the merge base's build runs on the data the head's migrations leave.
- `survives failing dependencies` (`code:outbound-call`, tier 1): every outbound call has a timeout, and a test meets the dependency erroring, slow and gone.
- `refuses bad configuration` (`code:config-read`, tier 1): `with_service.py --refuses NAME` boots with the setting missing and expects a non-zero exit that names it.
- `shuts down gracefully` (`code:listener`, tier 1): `with_service.py --graceful SECONDS` signals it mid-request and expects the request finished and the process gone in time.
- `incidents tighten a gate` (`always`, tier 1): each record under `docs/incidents/` has a `Bite:` line naming a bite of `quality/bites.toml` that reproduces it. `records.md` gains the incident record, blameless, which the agent proposes when the owner reports an incident.
- `backup restores` (`life:irreplaceable-data`, weekly): the latest backup restores into scratch and the deliverable boots on it.
- `production answers` (`life:deployed`, weekly and after a deploy): the load smoke against the live URL.

### What waits for a life event

- A one-way door waits for the owner only once the project is `deployed` or holds `irreplaceable-data`.
- New surface with no flag waits for the owner only once the project is `deployed`.
- The pipeline's critic and its fix loop run only once the project is `depended-on`. Before that a ticket is built by spec, implement and review, and the merge rule is unchanged.
- Guard paths, disputes and the ratchet hold from the first commit. The merge judge reads the life events at the merge base, so a change cannot loosen its own judge.

ADR 0028 supersedes, in part, ADR 0012's "from the first commit" and its walking skeleton, and ADR 0020's red gate with nothing to run before its trigger fires.

### Upgrading a 0.10 adoption

- Update the plugin and its pin line, and run `scripts/upgrade.py` for the edits it names.
- Add `- Life events:` under `## Gates` in `docs/process/binding.md`, and declare what is already true: `deployed` if others can reach the project, `irreplaceable-data` if it holds data you could not recreate, `depended-on` if people outside rely on it. A binding with no `- Life events:` line counts as declaring every event, so nothing is switched off by omission; `none` turns off the owner's review of one-way doors and unflagged surface and the pipeline's critic, so write `none` only for a project that is not live. Leaving one event out turns off what it guards for a project that has it.
- Add the `## Triggers` table from the template, one row per kind your code has, saying what marks an instance in this stack.
- Add the seven new rows to the Gates table. Each one whose trigger the code already fires is owed: bind it with `/ratchet:safeguard` before the next change that adds another instance. The rest are `later: <trigger>`.
- Rows you already bound stay bound. Nothing here unbinds a gate, and the ratchet does not loosen.

## 0.10.1

Fixes for the eleven issues found while dogfooding 0.10.0 (#20 to #31).

### The pipeline

- The spec and critic roles, whose trees are meant to be red, run `tier0` and only the tests they wrote, not `check`. Implement, fix and review still run `check`, and a review whose own `check` is red forces `request_changes`. (#24)
- A blocker or major finding whose kept test passes, because the code already holds, is resolved by that test: no fix round runs for it, and the review still reads it. (#25)
- The critic keeps its tests in one flat directory, apart from the unit tests: the one the binding's new optional `## Critique tests` section names, else `tests/critique/`, as `<slug>.<layer>.critique.test.<ext>`. (#22)
- The spec estimates the whole change, the critic's tests and the records included, against the change-size ceiling, and stops `blocked` with a proposed split when the ticket cannot fit. (#21)

### Gates

- `guard-diff` reads `pnpm-lock.yaml` (lockfile version 9), so a dependency the spec names and `pnpm add` writes is dependency-only. (#21)
- The change-size gate no longer counts the lockfiles `guard-diff` reads, their copies under `quality/snapshots/`, or dispute records under `docs/disputes/`, and counts a moved file by the lines changed in it. (#21, #22)
- `with_service.py` boots once more on a new port when the service exits before answering on a port it picked, and says so. An early exit prints the first and the last lines the service wrote, so its cause stays in view. (#29, #30)

### Guard

- A `cd` to a directory held in a variable set earlier on the same line (`S=/repo; cd $S && …`) is read as that directory. A relative write that could hit a guard path after a `cd` the guard cannot read is asked of the owner. A shell function that redefines `cd` makes the line unreadable. (#31, ADR 0024)

### Skills and route

- `/ratchet:adopt` no longer copies `.claude/settings.json` from the templates; `just settings` writes it last, once the manifest is filled, so its rules no longer lock the manifest the adoption must fill. (#20)
- `drain.py` and the feature preflight resolve a local ticket by the number its file name starts with, and refuse a number two files share, naming both. (#26)
- `/ratchet:feature` shortens a settling commit subject to 72 characters by dropping whole words from the end of the slug. (#27)
- The route sends a local spec that states no conjecture or operability to `/ratchet:conjecture <spec>` before `to-tickets`, so its tickets inherit both and none is red at the preflight. (#28)

### Upgrading a 0.10.0 adoption

Update the plugin and its pin line. Nothing else is required. To place the critic's tests elsewhere than `tests/critique/`, add a `## Critique tests` section to `docs/process/binding.md` from the template, and make sure the test runner includes that directory.

## 0.10.0

A change the gates can judge now merges without the owner, and the owner is asked only what shapes the product or cannot be taken back. Ratchet ships the questions the method asks of each application type and no tool for any stack, and an adopted repository proves that each gate it binds can go red. The ADR numbers below are the plugin's own, in `docs/adr/`.

### Licence

- Ratchet is released under the MIT licence.

### Merging

- A pull request merges without the owner when its gates are green, the review approves, no blocker or major finding is open, no guard path changed other than by an addition to a record or a tightened threshold, it goes through no one-way door and tier 2 is not red on the default branch. Everything else waits for the owner, with the reasons written on the pull request. (ADR 0021)
- `scripts/merge_ready.py`, behind the new `merge-ready` entry point, is the judge. It reads commits only and prints `merge: agent` or `merge: owner` with one reason per line.
- On GitHub the new `merge.yml` workflow runs after `ci` from the default branch and merges each pull request the judge passes. With no forge, the new `merge <branch>` entry point judges the branch, runs `check` on the merge result and merges it. When the judge leaves the merge to the owner, it prints the command the owner types and the `check-deep` to run after it.
- One-way doors are `[[door]]` tables in `guards/manifest.toml`, of three kinds: `change`, `rewrite` and `removal`. A door guards nothing; only the judge reads it.
- The guard hook asks on `git merge`, `git cherry-pick` and a pull of another branch on the default branch, and refuses any command that moves, deletes or re-points the default branch's ref. (ADR 0016, ADR 0021)

### Records and questions

- An agent may add a glossary term, an `_Avoid_` item or a new ADR without asking. Changing or removing what the default branch holds still asks the owner. A guard group marked `edit = "append"` gets this treatment, and `guard-diff --fail-unless-additive` enforces it. The pull request lists every addition. (ADR 0014)
- An open question is `direction` (the options are different products) or `irreversible` (a wrong guess loses data, fixes a public contract, spends money or weakens a security rule). Everything else is assumed, given a refuter and listed in the pull request. Questions are asked after the work, and each answer is written on the ticket under `## Answers`. (ADR 0013, ADR 0022)
- `/ratchet:conjecture` no longer asks the owner to accept its draft.
- `scripts/questions.py` logs each answer in `.ratchet/questions.tsv`. When a question's last three answers took the recommendation, the route proposes a standing answer for `AGENTS.md`. It never proposes one for a `direction` question. (ADR 0022)
- Questions arrive as dialogs. The stance in every session and the `AGENTS.md` template tell agents to ask through the question tool, one decision per question with the recommended option first, whichever plugin's skill is asking. An existing adoption gets the stance from the plugin, and the conformance gate names the `## Asking the owner` section while `AGENTS.md` lacks it.

### The drain

- `/ratchet:feature` with no ticket builds every agent-ready ticket, each in its own git work tree, branch and pull request, at most three at once by default. Changes merge one at a time: a branch the default branch moved under is rebased and reviewed again. A ticket that cannot go on is parked and the rest continue. The run ends in one report of what merged, what waits and why, and every assumption made. `scripts/drain.py` holds the steps that need no judgement. (ADR 0023)
- The fix loop also runs for a finding whose test the critic kept failing, whatever its severity: such a test leaves `check` red, and the review could only refuse it.
- A change with no room left under the change-size ceiling stops early. The spec and implement roles report the gate's two numbers, and a change over two thirds of the ceiling ends `blocked` as too large, for the owner to split, before the stages that could only push it over.
- The orchestrator commits everything an approved run left in the work tree, not only the files the roles listed, and names an added term without quoting its _Avoid_ words.
- The change-size gate no longer counts the method's own records of a change (the spec and verdict record under `docs/features/`, tickets and change descriptions under `.scratch/`), which the pipeline writes after the review.

### Gates

- A gate with nothing to run is red on every stack. `none` is only for a property the project will never have. (ADR 0020)
- `scripts/hooks_installed.py` runs the commit hooks git would run. The feature preflight, the route and the template `ratchet` recipe are red until a commit would run tier 0, and print the repair. The new `hooks-install` entry point (`scripts/hooks_install.py`) installs the repository's own hooks from an agent, under a global `core.hooksPath` too, with no change of git config; a change of git config stays the owner's one command. The probe waits two minutes for a hook, not 20 seconds, and a hook that has not finished says a busy machine is the usual cause. A `buildable` ticket in `drain.py plan` says when the checkout is not fit to build on. (ADR 0015, ADR 0026)
- Every repository is asked about telemetry, feature flags, security testing and load testing, split across the tiers by cost. New rows include `feature flags declared`, `telemetry emitted`, `load smoke`, `configuration hardening`, `active security scan`, `load` and `telemetry arrives`. Flags are declared in `flags.toml`, checked by the shipped `scripts/flags.py`. (ADR 0012)
- Three shipped gates work for any service, in any language: `with_service.py` boots it and is the `smoke` gate, `load_smoke.py` sends concurrent requests and judges errors only (`load-smoke`), and `telemetry_sink.py` is an OTLP/HTTP receiver that is green only when each required signal arrived (`telemetry-e2e`). (ADR 0012)
- Every gate a repository binds to a tool of its own is shown to bite. `quality/bites.toml` holds a fault for each such gate, and an emptied collection for each gate that judges one. `scripts/project_bite.py` plants each fault in a scratch copy and requires the gate green without it and red with it. The tier 1 `bite` runs only when a change touches a gate; the tier 2 `bite-all` runs every bite. (ADR 0020)
- A stryker survivor's identity now ends in its place inside its unit, and a register entry excuses one mutant. An entry in the old form is red and names the entries to paste. (ADR 0018)
- New surface ships behind a flag or goes to the owner. The judge gives the reason `unflagged` when a change adds to a contract artefact or public-surface snapshot and declares no flag that is off, for the application types the flag question is asked of. (ADR 0025)
- A question may require a proof by name. `application-types.toml` lists three (`outside-the-seam` for telemetry, `broken-flag-state` for flags, `erroring-route` for the load smoke), a `[[bite]]` claims one with `proof`, and conformance is red while a bound row lacks one. (ADR 0025)
- `load_smoke.py` is red when every URL it requests is the readiness URL. A skeleton with no other route passes `--health-only`, and the smoke says so on every run.
- `mutation_survivors.py` judges any mutation tool through `--tool NAME --mutants FILE`, one JSON record per mutant. mutmut and Stryker output is still read directly.
- `coverage_groups.py` reads LCOV as well as Cobertura, and counts a Cobertura line once where a report repeats it under `<methods>`. A ratcheted group measured on such a report may read slightly lower on its next run.
- The binding's `- Commit hooks:` line may name a hook mechanism other than the pre-commit framework. The probe of `hooks_installed.py` is still the proof.
- A gate over the change runs through the new `scripts/changed.py`, which hands it the base and judges nothing on the adoption, the change whose base holds no binding; `bite --changed` proves nothing there, and in a scratch copy of the bite proof the change is the planted fault. `mutation_survivors.py` takes the status `unviable`, counts it apart and is red when no mutant was tested. `parallel.py` takes `--alone` for gates that judge elapsed time, `RATCHET_JOBS` caps the gates at once and the bite proof's scratch copies alike, and the runner and the bite proof end what a gate left running. The first scratch copy is set up alone. The drain ends any process whose program is a file of a work tree it removes, and prints its id: a service an agent started by hand is in no gate's process group.
- A gate that requests the deliverable's routes from outside (interface conformance, the scans, the load smoke and the load test) boots it with every flag due for removal on: `flags.py --temporary` prints those keys, and the template's `flags_on` and `probed` hand them to the flag seam's override. `smoke`, the end-to-end suite and the off half of `flag-states` judge the defaults. A scan is fed the contract's routes and its bite plants the fault on one of them. Adopt names the bite each shipped service gate needs.
- The guard asks once for a call that gives local tickets the agent-ready status, and names each: a command line or a patch that names the label and writes a ticket now asks, where a shell write passed unseen. `/ratchet:conjecture` writes an `## Operability` block (flag, signal, load, security surface) and the feature preflight refuses a ticket that leaves out a line its application types are asked. A line counts as unfilled only when it is blank, a bare `none`, the template's own words or nothing but `<...>` placeholders, so real text that quotes angle brackets passes, and the red says which of these it found. The fork test has one wording in `pipeline.md`, which the Spec role's prompt carries and the conjecture skill cites.
- The Antigravity page names `RATCHET_PLUGIN` and the plugin root as the other five do, and every list of harnesses names all six. A service that exits before it answers now reports the command as it ran, where, for how long, and that it printed nothing when it did. A pinned image that fetches at run time is not pinned.
- The weekly gates run: a new `weekly` entry point and `weekly.yml` workflow, where a red run opens one issue or comments on the open one.
- The weekly issue holds the output of each red gate, read from the runner's log by the new `scripts/red_gates.py`, where it held the last 60 lines of the whole log, which the green gates' output could fill. A log it cannot read as a `parallel.py` log still gets those 60 lines.
- A ceiling reports on a pull request and blocks on the default branch and nightly (`budget.py --over report`), and CI holds each gate's job to its tier's ceiling (`--tier`).
- Local tiers and CI run the plugin at one commit. The binding's `- Ratchet plugin: <version> at <commit>` line is the pin, every workflow `ref` must equal it, and `scripts/plugin_pin.py` runs at the start of each tier. It is red when the plugin in use is older than the pin, or another commit of the same version. A newer plugin is green and says on every run that the tier judges by its gates and CI by the pinned one's, with the line to change; the route offers the upgrade, and the newer plugin's conformance gate is red while the repository lacks something it needs. (ADR 0027)
- The conformance gate names a tier list the CI templates read and the `justfile` lacks: `tier1_gates`, `tier1_sharded`, `tier2_gates` or `tier2_sharded`, each with the template's line to paste. Without them the `shape` job fails with "does not contain variable".
- `scripts/upgrade.py` reports an upgrade: what this plugin version needs that the repository lacks, file by file, the pin first, with the text to add and who may edit each file. It reads the conformance gate's rules and changes nothing.
- The conformance gate says what to add. A missing entry point names the template's row, and the recipe when the `justfile` lacks it. A missing pin prints the line for the plugin in use. It now also names the `## Asking the owner` section of `AGENTS.md`, and in a `justfile` the `changed` wrapper, `RATCHET_JOBS`, `--alone`, the temporary-flags boot and `hooks-installed` at the top of `ratchet`.
- Fuzz time follows the code. The template `fuzz` recipe takes `each` (seconds a target, 30) and `cap` (seconds in total, 600) in place of one fixed 600 second box, so tier 2 on a new project takes seconds. An adoption with `fuzz seconds="600"` keeps working; rebind it to the two parameters to get the saving.

### Guard hardening

- The hook reads a ref name, a repository and a sync the way git does. It refuses a push or fetch that deletes or re-points the default branch under any spelling git resolves, a tag named as a default branch, and a `git` aimed at another repository through `--git-dir`, `GIT_DIR` or their siblings. A sync on the default branch passes only when git resolves its source to the remote's default branch. (ADR 0024)
- The merge workflow counts a `ci` run only when it tested this pull request against the default branch, and tier 2 only from runs on a commit of the default branch; `scripts/forge_runs.py` decides both. A pull request that was retargeted, or whose branch had a pull request against another base, is the owner's to merge.
- The merge job writes its `merge: owner` comment on a pull request it leaves alone for a reason the owner must act on, where it wrote only a line in its log: a pull request from the same branch against another base, a base that was changed, a pull request against another branch, or a finished `ci` run that names none. A red or pending `ci` stays a log line, since the pull request's own checks say it. `forge_runs.py ci --report` decides which reasons are the owner's. (ADR 0024)
- The judge gives the reason `file` when a guard, door or record path is a symbolic link or a submodule.
- A glossary addition is refused when its term mixes scripts or looks like an existing term, or when the new text holds a setext underline or raw HTML.
- The drain's queue directory is the user's own, mode 0700, and `clean` removes only registered work trees inside it.

### Application types, no presets

- A binding declares one or more of six application types (`service`, `web-ui`, `app`, `cli`, `job`, `library`) on a `- Application types:` line. `skills/method/application-types.toml` says which questions apply to each type. A row that does not apply says `none: not a <type>`. A row that applies names a tool, or `none` with a reason and an ADR that accepts the gap. A row is never dropped, and an empty Tool cell is red. (ADR 0017)
- Tools are chosen at adoption, by the agent or by the owner when they have an opinion, and checked against their documentation.

### Speed

- The binding's Speed section states six concepts: Parallel, One pipeline, Shards, Cache, Affected only and Ceilings. Tools are named only as examples. (ADR 0019)
- `scripts/parallel.py` runs a tier's gates at once, prints seconds per gate, appends timings to `.ratchet/timing.jsonl` and names every red gate. The template adds `check-fast`, which stops at the first red.
- The feature preflight and the pipeline read the default branch from the checkout and the binding instead of assuming `main`.
- The CI templates read the tier lists from the `justfile` and the shard count from the binding's `- Shards: N` line, and run the long gates as gate by shard. Adding runners is that one number. The per-tier ceilings in seconds still only fall. (ADR 0019)

### Removed

- The stack presets under `skills/adopt/presets/` (`python-uv` and `typescript-pnpm`). What they taught is kept as rules any recipe must keep, in `skills/method/tiers.md`. (ADR 0017)
- The `guard-changes-present` job of the template `ci.yml`. It failed on every guard path, an added glossary term included; the merge judge now reports guard changes with reasons. (ADR 0021)
- The binding row `every checker bites`. It is replaced by `every changed gate still bites` (`bite`, tier 1) and `every gate bites` (`bite-all`, tier 2).

### Upgrading an 0.8 or 0.9 adoption

Update the plugin to 0.10.0 first. Then run `python3 <plugin>/scripts/upgrade.py` in the repository. It changes nothing: it prints each item below that the repository lacks, file by file with the pin first, with the text or template lines to add and who may edit each file, and exits 1 while anything is missing. It reads the conformance gate's rules, so `just conformance` names the same items one line each. Neither names the items under "Worth doing, not checked", nor three items that another gate names. The mutation gate names a stryker register entry in the old form (step 12), the load smoke names a smoke that requests only the readiness URL (step 14), and the feature preflight names a ticket without its `## Operability` lines (step 17). In a repository whose runner is not `just`, the conformance gate reads no recipe, so the `justfile` parts of steps 1, 2, 7, 10, 13, 15 and 16 are yours to check against the template. Files in the manifest's `edit = "deny"` groups (`guards/**`, `.claude/settings.json`) are the owner's to edit by hand.

An adoption made from a commit between two releases already carries some of these steps. Do only the steps whose items `upgrade.py` and the gates name; each item names its file, which maps it to a step below.

1. In `docs/process/binding.md`, under `## Runner`, add the pin line the conformance gate prints for the plugin in use, `- Ratchet plugin: <version> at <commit>`. From now on that line is the one home of the plugin's version: every later step that needs the commit reads it there. An ADR 0001 that names an older version stays as it is: it is an accepted record of the adoption, and the pin line, not the ADR, says what the gates run. Add `plugin-pin` to the `justfile` from the template, as the first dependency of each tier. With Claude Code the `justfile` falls back to the marketplace clone, and when the plugin updates, the clone moves past the pin: the tiers stay green, say so on every run, and print the line to change (ADR 0027).
2. In `docs/process/binding.md`, add the rows the template's Entry points table has and yours lacks: `tier0-tree`, `hooks-installed`, `hooks-install`, `check-fast`, `settings`, `merge-ready`, `merge`, `weekly` and `bite-one`. Every skill and hook of the method calls them by name, and the conformance gate now requires each. Add their recipes, with `bite` and `bite-all`, from the plugin's `skills/adopt/templates/justfile`.
3. In `docs/process/binding.md`, add `- Application types: <types>` under `## Gates`. Run `python3 <plugin>/scripts/application_types.py <type> [<type> ...]`, which prints `applies` or the Tool cell to write for each row a type can leave out. Write `none: not a <type>` on each row that does not apply. Give every remaining `none` an ADR number that exists in `docs/adr/`, and fill every empty Tool cell.
4. In the same Gates table, add the nine operability rows with their tiers and entry points, as the template binding has them: `feature flags declared`, `configuration hardening`, `telemetry emitted`, `changed flags off and on`, `load smoke`, `active security scan`, `load`, `telemetry arrives` and `no flag past its removal date`. Add their recipes from the template `justfile`. Add a `## Telemetry` and a `## Feature flags` section to the binding, and commit a `flags.toml` (an empty file declares no flags).
5. Replace the `every checker bites` row with the template's `every changed gate still bites` and `every gate bites` rows. Copy `quality/bites.toml` from the template, and add one `[[bite]]` for each row bound to a tool you chose, plus a `remove` bite for each gate that judges a collection. Then run `just bite-all`.
6. Rewrite the binding's `## Speed` section as the six lines of the template (`- Parallel:`, `- One pipeline:`, `- Shards: 1`, `- Cache:`, `- Affected only:`, `- Ceilings:`), each saying how this stack meets it.
7. In the `justfile`, replace the `tier0`, `tier0-tree`, `pre-commit` and `commit-msg` recipes with the template's, so the hook recipes answer `RATCHET_HOOK_PROBE`, and add the call to `hooks-installed` at the top of `ratchet`. Then run `just hooks-install`, which installs the commit hooks or prints the owner's command.
8. In `guards/manifest.toml` (owner), add the three `[[door]]` tables from the template. Bind each to its paths, or say why the repository has none with `none = "<reason>"`. To let agents add records, move `docs/adr/**` and `GLOSSARY.md` from `decisions` into a `records` group with `edit = "append"`, as the template does.
9. Regenerate `.claude/settings.json` (owner) with `just settings`. 0.10 denies the commands that move the default branch's ref, and an `append` group gets no Edit rule.
10. With a forge, copy `.github/workflows/merge.yml` and `weekly.yml` from the template and replace each `<ratchet-sha>` with the commit of the binding's `- Ratchet plugin:` line (step 1). Replace `ci.yml` and `deep.yml` with the template's too: the 0.8 copies keep the `guard-changes-present` job and do not read the shard count, and the template's pass `--over` and `--tier` to `budget.py`. Make every other workflow `ref` that checks the plugin out equal that commit. The `shape` job of `ci.yml` and `deep.yml` reads the gates of each tier from the `justfile` with `just --evaluate`, so add the template's `tier1_gates`, `tier1_sharded`, `tier2_gates` and `tier2_sharded` variables. Each `_gates` list names the gates your tier's recipe runs, and each `_sharded` list the gates of that tier whose tool can run one `SHARD` of `SHARDS`, or `""` for none; run the tier from its list, as the template's `tier1` and `tier2` do, so a local run and CI read one list. Without the variables `shape` fails with "does not contain variable", and the conformance gate names each missing one. With no forge, skip this step: the local recipes need only the variables they use.
11. Add a `## Operability` section to the change template: `.github/pull_request_template.md`, or with no forge the file the binding's `- Change template:` line names. It holds the flag, the telemetry, and what the security and load gates ran.
12. If `quality/mutation-register.toml` holds stryker entries, run the mutation gate. Each entry in the old identity form is red and names the entries to paste, one per mutant you judge equivalent. Replace them, then run `just mutation`.
13. Add the `weekly` recipe to the `justfile` from the template, with its four gates.
14. In `quality/bites.toml`, claim each proof the conformance gate names with `proof = "<name>"` on a bite that plants that fault. If the load smoke requests only the readiness URL, give it a real route, or `--health-only` while the service has none.
15. In the `justfile`, copy the template's `changed`, `jobs` and `alone` variables and its `parallel` line. The cap on the gates at once is now read from `RATCHET_JOBS`: a machine that set another variable, such as `JOBS`, sets `RATCHET_JOBS` instead. Run each gate over the change as `{{changed}} -- <command>`, with `{base}` where the command names the commit it compares with, in place of a merge-base variable of your own.
16. For a service, copy the template's `flags_on` and `probed` variables, bind `flags_on` to the override your flag seam reads, and boot `load-smoke`, `api-deep`, `dast`, `pentest`, `load` and `load-soak` through `{{probed}}`. `smoke` and `telemetry-e2e` keep `{{booted}}` and judge the defaults. If your `booted` passes a flag override of its own, such as every flag on, move it into `flags_on` and drop it from `booted`; otherwise `smoke` and `telemetry-e2e` go on judging the flags on while the method says they judge what ships.
17. Run `/ratchet:conjecture <ticket>` on each open agent-ready ticket, or once on their spec: the feature preflight now asks the `## Operability` lines of the application types the binding declares.
18. Add the `## Asking the owner` section of the plugin's `skills/init/templates/AGENTS.md` to `AGENTS.md`.

Then run `just conformance`.

#### Worth doing, not checked

No gate reads these. Each is safe to leave, and each is worth doing.

- Rebind `fuzz seconds="600"` to the template's `fuzz each="30" cap="600"`, so tier 2 on a small project takes seconds.
- When step 16 moves a flag override out of `booted`, rewrite the binding's `## Feature flags` section to say which gates boot with which flags.
- With no forge, have the machine's scheduler run `just weekly` (step 13).

## Earlier versions

Versions before 0.10.0 have no changelog entries. Their history is in the git log.
