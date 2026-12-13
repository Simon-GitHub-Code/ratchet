# Ratchet

[![ci](https://github.com/Simon-GitHub-Code/ratchet/actions/workflows/ci.yml/badge.svg)](https://github.com/Simon-GitHub-Code/ratchet/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

When coding agents write most of your code, approving every pull request is either your bottleneck or a rubber stamp. Ratchet moves code review into deterministic, tamper-resistant quality gates that only ever tighten.

Changes the checks can verify merge without you. Your attention stays on what the product should do and the handful of changes that genuinely need a human call.

Ratchet `1.0.0` ships as a **compiled, zero-dependency Rust CLI** (`ratchet`), an **incremental gate daemon** (`ratchetd`), a **5-panel terminal UI** (`ratchet tui`), and a **coding-agent plugin** wired for Claude Code, Antigravity, Grok, Codex, pi, and OpenCode. Prebuilt static binaries attach to every `vX.Y.Z` GitHub Release with `SHA256SUMS` verification, and `hooks/ratchet-hook.sh` resolves and verifies the matching binary automatically.

## Contents

- [Why Ratchet](#why-ratchet)
- [Two modes: Safety and Method](#two-modes-safety-and-method)
- [Quick start](#quick-start)
- [What Ratchet verifies](#what-ratchet-verifies)
- [Formal verification and deterministic simulation](#formal-verification-and-deterministic-simulation)
- [Tamper resistance and assurance certificates](#tamper-resistance-and-assurance-certificates)
- [Day to day](#day-to-day)
- [Commands and CLI](#commands-and-cli)
- [Observability, daemon, and TUI](#observability-daemon-and-tui)
- [Companion plugins and extensibility](#companion-plugins-and-extensibility)
- [Harness support](#harness-support)
- [Upgrading](#upgrading)
- [Limits](#limits)
- [Documentation](#documentation)
- [Developing Ratchet](#developing-ratchet)
- [License](#license)

## Why Ratchet

Agents write code faster than a human can review it. Reading every diff creates a queue; approving blindly controls nothing; letting an agent grade its own tests invites tautological checks that go green on broken code.

Ratchet enforces four rules:

1. **A change merges only when no failing check or open finding remains.** Every change is tested as a conjecture that could be wrong. A failing gate, an open review blocker, or an unanswered product question stops the merge until fixed or formally disputed in writing.
2. **Checks only tighten.** Recorded quality thresholds only rise. Tier timing ceilings only fall. Guarded files (`guards/manifest.toml`) are protected by harness hooks so an agent cannot weaken the checks judging its own branch.
3. **Every gate must prove it bites.** A check nobody has seen fail cannot be trusted. Each gate carries a planted fault in `quality/bites.toml` with a diagnostic signature: the gate must fail with the fault for the right reason and pass without it.
4. **Safeguards arrive when the risk arrives.** New repositories start with a fast floor that runs in seconds. Route smoke tests arrive with your first route, timeouts with your first outbound call, and restore drills when you declare irreplaceable data.

## Two modes: Safety and Method

Ratchet runs in two explicit modes so it protects every repository without unnecessary ceremony:

| Mode | Where it runs | What it enforces |
| --- | --- | --- |
| **Ratchet Safety** | Any repository without a Ratchet binding (and without `.ratchet-ignore`) | Fast PreToolUse guard rails (~3 ms) against destructive git operations, force pushes, unsafe hook bypasses, and accidental writes outside the workspace. No gate setup required. |
| **Ratchet Method** | Adopted repositories (`ratchet.toml` or `docs/process/binding.md`) | Full tiered deterministic gates, rising ratchet thresholds, protected guard paths, blind holdouts, tamper-resistant test rules, independent review pipeline, and automated merge judgement (`merge: agent` vs `merge: owner`). |

Drop a `.ratchet-ignore` file in a throwaway scratch repo to silence session banners during spikes.

## Quick start

### 1. Install the plugin and CLI

Install in Claude Code (standalone, zero required plugin dependencies):

```bash
claude plugin marketplace add Simon-GitHub-Code/ratchet
claude plugin install ratchet@ratchet
```

For Antigravity, Grok, Codex, pi, or OpenCode, see [Harness support](#harness-support).

If an install or update fails with `Permission denied (publickey)`, run the same command with `CLAUDE_CODE_PLUGIN_PREFER_HTTPS=1`.

Prebuilt `ratchet` binaries (`linux-x86_64`, `linux-aarch64`, `macos-aarch64`, `macos-x86_64`) are downloaded on demand and verified against `SHA256SUMS` by `hooks/ratchet-hook.sh`, cached under `~/.ratchet/bin/<version>/<target>/ratchet`, or downloadable directly from [GitHub Releases](https://github.com/Simon-GitHub-Code/ratchet/releases). In offline environments, place `ratchet` on `PATH` or point `RATCHET_BIN` at the binary; `pre-tool` fails closed (exit `2`) if no binary is available.

### 2. Choose an adoption path

#### New repository — 5-minute Instant Floor

Start with a fast, working floor in minutes from the CLI or via slash commands:

```bash
# Detect your stack, verify a signed stack pack, and write ratchet.toml + guards + compact CI
ratchet adopt --apply
```

Or run interactively inside your coding agent:

| Command | What happens |
| --- | --- |
| `/ratchet:init` | Asks four or five questions about what you are building, writes `AGENTS.md`, sets up tracker config, and optionally creates a private GitHub repo. |
| `/ratchet:adopt` | Sets up the floor gates, proves each gate fails on a planted fault (`quality/bites.toml`), wires guards and reusable 17-line CI workflows, and opens the adoption PR. |
| `/ratchet:next` | Prints the single next command to run, why, and what comes after it. |

Signed first-party stack packs (`packs/rust-cargo`, `packs/python-uv`, `packs/ts-pnpm`, `packs/go`) are Ed25519-signed and verified against `packs/registry.pub` before use, keeping core Ratchet stack-neutral. You can also adopt any stack with no pack at all.

#### Existing repository — Brownfield Shadow Mode

Evaluate Ratchet on a live codebase with zero workflow disruption before enforcing anything:

```bash
# 1. Start shadow mode: installs read-only observation without blocking commits or PRs
ratchet adopt --shadow --apply

# 2. See what Ratchet would have caught locally (never posts public comments or fails CI)
ratchet shadow-report --since-commits 20

# 3. When ready, graduate to enforced Ratchet on a dedicated branch
ratchet enforce --apply
```

#### Migrating a `docs/process/binding.md` repository to `ratchet.toml`

```bash
ratchet migrate --apply
ratchet docs --write   # optionally renders a read-only docs/process/binding.md view
```

## What Ratchet verifies

Ratchet organizes checks into three deterministic tiers declared in `ratchet.toml` (or `docs/process/binding.md`):

- **Tier 0 (commit / seconds):** formatting, strict lint, strict types, secrets, commit subjects, structural complexity limits, and Ratchet's own guard/manifest checks.
- **Tier 1 (PR / minutes):** unit and integration suites (zero skipped or assertion-free tests), changed-code mutation testing, anti-tautology checks, diagnostic-matched bites, contract/adapter parity, and complexity-weighted change escalation.
- **Tier 2 (main & nightly):** full mutation sweeps, property/fuzz runs, formal model checks, deterministic simulation tests, and long-running stability suites.

### Complexity-first structural limits (no raw line/file cliffs)

Arbitrary line and file limits push agents into artificial fragmentation. Ratchet enforces structural metrics that catch real complexity and bloat instead:

- Hard Tier 0 limits on cyclomatic complexity, nesting depth, function parameters, module cohesion (LCOM4), efferent coupling, diff-scoped zero new clones, and single-caller pass-through wrappers.
- Tier 1 ratchet ensuring hotspot complexity does not rise.
- Soft `merge: owner` escalation keyed to added `decision_points` and `architecture_parts`, automatically exempting net-negative refactors and pre-deployment greenfield builds.

### High-assurance verification catalogue

Ratchet's safeguard triggers (`code:<kind>` and `life:<event>`) materialize concrete deterministic gates as the codebase grows:

- **API & wire safety:** deterministic error-envelope contracts, wire-compatibility checks, outbound timeout/retry bounds, SSRF protection, and bundle-size budgets.
- **Data & runtime hygiene:** bounded query/call amplification (`n-plus-one-query`), test-double parity against real adapters, zero skipped or assertion-free tests (`ratchet quality junit-slice --no-skipped`), and config/flag documentation parity.
- **Reusable GitHub Actions:** `reusable-ci.yml`, `reusable-deep.yml`, and `reusable-merge.yml` shrink per-repository workflow files to 17–20 lines while keeping every CI check pinned to your Ratchet release tag.

## Formal verification and deterministic simulation

`ratchet formal` turns formal methods and simulation testing into everyday CLI gates with content-addressed caching, visual Mermaid counterexamples, and runnable failing regression stubs:

```bash
ratchet formal init                               # scaffold formal/manifest.toml
ratchet formal check                              # run BFS, TLC, Quint, Lean (with sorry/axiom guard), or bounded checks
ratchet formal trace --from counterexample.json   # render Mermaid stateDiagram-v2 + failing regression stub
ratchet formal dst --seeds 256                    # run Deterministic Simulation Testing with VirtualClock & FaultScheduler
ratchet formal trace-check                        # validate runtime / OpenTelemetry / DST traces against the state machine
ratchet formal policy --compare old.toml new.toml # prove RBAC/ABAC invariants universally + export SMT-LIB2
ratchet formal refine                             # lockstep model-vs-implementation check with delta-debug minimal shrinking
ratchet formal conservation                       # verify exact integer/rational double-entry ledger conservation
```

Every failing `dst`, `check`, or `refine` run prints a deterministic `SEED=<u64>` or minimal trace so any agent or engineer can replay the exact failure locally.

## Tamper resistance and assurance certificates

A test suite written by the same agent that wrote the implementation can easily pass by asserting what the buggy code does. Ratchet layers independent controls against self-grading:

- **Blind spec-first holdouts (`/ratchet:holdout`):** Holdout tests derived from the spec live under paths locked by `[ratchet:holdout-lock]`. Implementer agents cannot read or edit them; only the test runner executes them, with universe accounting (`ratchet quality universe`) to prevent selective omission.
- **Anti-tautology & immutable ground truth:** `tests/ground-truth/**` is write-locked by the PreToolUse guard. `ratchet quality test-tamper` flags PRs that weaken or delete pre-existing assertions and routes them to `merge: owner`. Mutation reporting splits black-box contract tests from white-box unit tests so internal mocks cannot mask missing contract coverage.
- **Diagnostic-matched bites:** Every bite in `quality/bites.toml` must match its expected diagnostic pattern (`expect`), rejecting accidental crashes (`SyntaxError`, `ImportError`, missing binary) as `FALSE BITE`.
- **Out-of-band signed review attestations:** Enabling `[review_attestation] required = true` (via the isolated `independent-review-attest` CI job or `ratchet attest review-sign`, write-locked under `~/.ratchet/attestations/` by `[ratchet:attestation-lock]`) makes review verdicts unforgeable by coding agents.
- **Software Assurance Certificates (`ratchet attest`):** Generates and verifies Ed25519-signed in-toto / SLSA assurance bundles recording the exact commit, gates, bites, holdouts, formal proofs, and review attestations that passed.

## Day to day

### Pick the lane that fits

| Need | Lane | How to run it |
| --- | --- | --- |
| Explore an idea quickly | **Spike & Explore** | Throwaway directory with `.ratchet-ignore` (or `mattpocock-skills:prototype` / `pstack:arena` if installed) |
| Pair interactively on one change | **Interactive Build** | Work on a branch with `ratchet check` / `just check` (or `pstack:poteto-mode` if installed) |
| Ship agent-ready tickets unattended | **Unattended Pipeline** | `/ratchet:feature [ticket]` or `/ratchet:drain` (isolated spec, implement, critic, and review roles with checkpoints and merge judge) |
| Diagnose a hard bug or perf regression | **Bug & Perf** | Competing-hypotheses diagnosis with a failing regression test (or `mattpocock-skills:diagnosing-bugs` / `pstack:benchmark-checklist` if installed) |
| Harden or clean up the repo | **Maintain & Harden** | `/ratchet:safeguard`, `/ratchet:architecture`, `/ratchet:prune`, `/ratchet:audit` |

### What merges automatically vs. what waits for you

- **Merges automatically (`merge: agent`):** Every tier gate is green, an independent review approved with zero open findings (signed when attestation is required), and no protected guard paths or pre-existing test contracts were weakened.
- **Waits for you (`merge: owner`):** Edits to guard paths (checks, thresholds, manifests, dependencies, ADRs, agent instructions), written agent disputes, non-clean reviews, weakened pre-existing test assertions, high-complexity escalations, or irreversible post-deployment changes without feature flags.

## Commands and CLI

### Compiled Rust CLI (`ratchet`)

| Command | Purpose |
| --- | --- |
| `ratchet check [--tier 0\|1\|2] [--daemon]` | Run tiered gates (automatically uses `ratchetd` warm cache when running) |
| `ratchet check-push` / `ratchet check-deep` | Run pre-push (Tier 0 + 1) or deep (Tier 2) gates |
| `ratchet gate <name> [args...]` | Run any built-in zero-dependency gate (`commits`, `pins`, `markers`, `suppressions`, `prose`, `ratchet-lowered`, `guard-diff`, `change-size`, `snapshots`, `settings`, `comments`, `flags`, `hooks-installed`, `hooks-install`) |
| `ratchet daemon <start\|stop\|status\|workspace\|invalidate>` | Manage the local `ratchetd` incremental gate daemon |
| `ratchet tui [--once]` | 5-panel live terminal UI (gates, ceilings, daemon cache, owed debt, guards) |
| `ratchet adopt [--shadow] [--pack <id>] [--apply]` | 5-minute Instant Floor adoption or Brownfield Shadow Mode |
| `ratchet shadow-report` / `ratchet enforce` | Aggregate local shadow findings and flip a repo to enforced mode |
| `ratchet safeguard [--trigger <t>] [--apply]` | Materialize owed safeguards on demand |
| `ratchet formal <init\|check\|trace\|dst\|trace-check\|policy\|refine\|conservation>` | Run executable formal verification and Deterministic Simulation Testing |
| `ratchet quality <subcommand>` | Run coverage groups, mutation planning/survivors, anti-tautology, test-tamper, blind holdouts, universe accounting, JUnit slice, and load-smoke checks |
| `ratchet attest <keygen\|review-sign\|generate\|verify\|report>` | Manage out-of-band review attestations and Software Assurance Certificates |
| `ratchet bite` / `ratchet merge-ready` / `ratchet watch-ci` | Run bite proofs, evaluate merge policy, and watch GitHub Actions runs |
| `ratchet ci <jobs\|budget\|forge-runs\|already-proven\|...>` | Run CI job shaping, ceiling budgets, proof skipping, and report helpers |
| `ratchet pack <list\|verify\|detect\|sign>` | Inspect and verify Ed25519 Signed Stack Packs |
| `ratchet stats` / `ratchet fleet` | Local telemetry, empirical gate catch-rate pruning, and local/SSH fleet scans |
| `ratchet hook <event>` | Zero-dependency PreToolUse / PostToolUse / Stop / SessionStart / SubagentStart guard engine (~3 ms) |
| `ratchet next` / `ratchet route` / `ratchet status` / `ratchet audit` / `ratchet doctor` / `ratchet dispute` | Fast repository routing, status dashboard, compliance audit, diagnostics, and disputes |
| `ratchet conformance` / `ratchet upgrade` / `ratchet migrate` / `ratchet docs` | Audit method conformance, upgrade pins/workflows, migrate to `ratchet.toml`, and render read-only `binding.md` |

### Agent slash commands

| Command | Purpose |
| --- | --- |
| `/ratchet:help` | Command guide and workflow overview |
| `/ratchet:init` | Bootstrap `AGENTS.md`, tracker config, first commit, and optional GitHub remote |
| `/ratchet:adopt` | Bring a repository onto Ratchet Method with proven gates and CI |
| `/ratchet:next` | Print the exact next command, why, and what follows (`--summary`, `--fleet`) |
| `/ratchet:spec <ticket or spec>` | Write `## Intent & Invariants` (approach, invariants, falsification checks, holdouts, traceability) and settle open product choices in one message (`/ratchet:conjecture` remains as a silent alias) |
| `/ratchet:holdout` | Author blind spec-first holdout checks locked from implementer agents |
| `/ratchet:feature [ticket]` | Build one agent-ready ticket through isolated spec, implement, critic, and review roles |
| `/ratchet:drain` | Drain the ready ticket queue sequentially with checkpoints and quarantine isolation |
| `/ratchet:safeguard [event]` | Wire owed safeguards or declare `deployed`, `irreplaceable-data`, or `depended-on` |
| `/ratchet:architecture` | Review system architecture when shape changes or revisit prior ADRs (with executable ADR tripwires) |
| `/ratchet:status` / `/ratchet:doctor` | Sub-second repository dashboard and environment/pin/hook diagnostics |
| `/ratchet:audit` | Read-only compliance, performance, and catch-rate audit (`--fast`, `--area`, `--fix-plan`, SARIF 2.1.0) |
| `/ratchet:dispute` | List, inspect, and resolve written agent disputes against gates |
| `/ratchet:upgrade` / `/ratchet:fill` | Upgrade a repository to the installed Ratchet version and fill newly required rows |
| `/ratchet:prune` | Clean up owed comment debt or stale documentation on a dedicated branch |

## Observability, daemon, and TUI

- **Incremental daemon (`ratchetd`):** Watches the workspace dependency graph (`Cargo.toml`, `pyproject.toml`, `package.json`, `go.mod`), pre-warms unchanged package gates in the background, and serves warm `ratchet check` calls in ~11 ms.
- **5-panel TUI (`ratchet tui`):** Shows live gate status, tier ceiling headroom, daemon cache hit rate, `quality/owed.toml` debt, and active guard rules.
- **Local-first telemetry (`~/.ratchet/telemetry/`):** Records gate timings, catches, guard denials, and run outcomes locally with zero cloud telemetry. `ratchet stats` surfaces slow gates and empirical catch rates so dead gates can be pruned instead of accumulating noise. `ratchet fleet` scans local checkouts and configured SSH hosts to track versions, pins, and health across all your repositories.

## Companion plugins and extensibility

Ratchet runs **100% standalone** with zero required plugin dependencies, and never forces any companion plugin.

1. **Zero-config auto-detection:** If you install any subset of [`mattpocock-skills`](https://github.com/mattpocock/skills), [`pstack`](https://github.com/michael-denyer/pstack-claude), or [`impeccable`](https://github.com/pbakaus/impeccable), Ratchet detects them automatically and hands off discovery, TDD, visual design, or interactive pairing cleanly.
2. **Plugin-agnostic hooks (`~/.ratchet/config.toml`):** Any user or team can attach custom session preambles or pipeline role hooks (`spec`, `implement`, `review`, `critic`) to their own skills or playbooks without modifying Ratchet.

## Harness support

The compiled guard engine (`hooks/ratchet-hook.sh` -> `ratchet hook <event>`) supports all six runtimes:

| Harness | Guard & Gates | Feature Pipeline | Notes |
| --- | --- | --- | --- |
| [Claude Code](docs/harness/claude-code.md) | Live | Yes (`workflows/pipeline.js`) | Home harness; full plugin marketplace and workflow support. |
| [Antigravity](docs/harness/antigravity.md) | Live | Yes (`workflows/pipeline.py`) | Live `PreToolUse`/`PostToolUse`/`Stop`/`SessionStart` hooks and versioned `~/.ratchet/versions/<ver>` pin cache. |
| [Grok](docs/harness/grok.md) | Live | Role-based | Verified guard denials on force push and locked files in live sessions. |
| [pi](docs/harness/pi.md) | Live | Role-based | Skills and TypeScript guard adapter (`adapters/pi/ratchet-guard.ts`) calling `hooks/ratchet-hook.sh`. |
| [Codex](docs/harness/codex.md) | Wired | Role-based | Guard protocol and native `hooks/hooks.json` loader. |
| [OpenCode](docs/harness/opencode.md) | Wired | Role-based | TypeScript adapter (`adapters/opencode/ratchet-guard.ts`) calling `hooks/ratchet-hook.sh`. |

## Upgrading

Update the installed plugin for your harness:

```bash
# Antigravity (replaces ~/.gemini/config/plugins/ratchet/ in place):
agy plugin install https://github.com/Simon-GitHub-Code/ratchet

# Claude Code (marketplace first):
claude plugin marketplace update ratchet
claude plugin update ratchet@ratchet
```

If you also keep a `ratchet` copy on `PATH` (for example `~/.local/bin/ratchet`), refresh it from `hooks/ratchet-hook.sh --resolve`, which downloads and SHA-256 verifies the binary matching the installed plugin into `~/.ratchet/bin/<version>/<target>/ratchet`:

```bash
# Antigravity:
install -m 0755 "$("$HOME/.gemini/config/plugins/ratchet/hooks/ratchet-hook.sh" --resolve)" ~/.local/bin/ratchet

# Claude Code (or any plugin checkout / RATCHET_PLUGIN_ROOT):
install -m 0755 "$("$PLUGIN_DIR/hooks/ratchet-hook.sh" --resolve)" ~/.local/bin/ratchet
```

Adopted repositories pin their Ratchet release in `ratchet.toml` (or `docs/process/binding.md`). To upgrade a repository in one non-destructive change:

```bash
# Inside your coding agent:
/ratchet:upgrade

# Or directly from the shell:
ratchet upgrade --apply
```

Upgrades never loosen gates. Any new check that requires human judgement is recorded in `quality/owed.toml` (counted, non-blocking, and monotonically decreasing between upgrades).

## Limits

Ratchet asks agents to state where their work is weakest. The same applies here:

- **The guard is not a security sandbox.** PreToolUse hooks stop ordinary agent file edits and shell commands, not a hostile process running inside your account. See [ADR 0033](docs/adr/0033-an-agent-changes-a-guard-path-on-a-branch-and-the-owner-decides-at-the-merge.md).
- **Out-of-band review signing is opt-in by default.** Without `--require-attestation` / `[review_attestation] required = true`, `docs/features/<slug>/verdict.json` lives in the repository. Enable out-of-band signing (isolated CI job or `~/.ratchet/attestations/` under `[ratchet:attestation-lock]`) to close agent verdict forgery.
- **Green is not proof of absence of bugs.** Deterministic gates and formal models catch the failure modes they specify; an unspecified requirement can still slip through.
- **Unattended pipelines spend tokens.** Isolated spec, implement, critic, and review roles take 5–12 agent turns per ticket. Use the Interactive Build lane for quick paired work.
- **Some harnesses have less live mileage than Claude Code and Antigravity**, as shown in the harness table above.

## Documentation

| Read | For |
| --- | --- |
| [`skills/method/SKILL.md`](skills/method/SKILL.md) | Compact method routing index and behavioral card loaded by agents |
| [`skills/method/`](skills/method/) | Topic pages: contract, tiers, ratchet, guards, disputes, pipeline, records, architecture |
| [`docs/gates.md`](docs/gates.md) | Every built-in gate, its tier, and the question it answers |
| [`docs/layout.md`](docs/layout.md) | Repository directory layout |
| [`docs/model/README.md`](docs/model/README.md) | Explicit state-machine models for Ratchet's own internals |
| [`docs/harness/`](docs/harness/) | Per-harness install commands and hook wiring |
| [`docs/adr/`](docs/adr/) | Architecture Decision Records with reversal costs and executable tripwires |
| [`evals/`](evals/) | Empirical stance and first-hour adoption evaluations |
| [`CHANGELOG.md`](CHANGELOG.md) | Version-by-version release notes |

## Developing Ratchet

Prerequisites: Rust stable (MSRV 1.85, edition 2024), `cargo-llvm-cov`, `uv`, `just`, Node 22.13+, and the `claude` CLI.

```bash
git clone https://github.com/Simon-GitHub-Code/ratchet
cd ratchet
just rust-lint rust-test rust-cov rust-build
just check
```

Ratchet dogfoods its own method:
- **100% Rust line coverage** across `crates/ratchet-{core,guards,cli}` (`cargo llvm-cov --workspace --fail-under-lines 100`) with zero external crate dependencies (`unsafe_code = "forbid"`, clippy pedantic + `unwrap_used`/`expect_used`/`panic` denied).
- **Zero Python runtime code** in `hooks/` or `scripts/`; all runtime hooks, gates, conformance, upgrade, and CI helpers execute from the compiled `ratchet` binary.
- **100% statement and branch coverage** on the `evals/first-hour/first_hour/` evaluation harness.
- **Self-testing gates:** `just bite`, `just conformance-self-test`, `just lowered-smoke`, and `just tier0` (including the shipped-skill stack-leak gate).

## Credits

Ratchet runs standalone and optionally composes with [mattpocock-skills](https://github.com/mattpocock/skills), [pstack](https://github.com/michael-denyer/pstack-claude), and [impeccable](https://github.com/pbakaus/impeccable). Historical background on falsification-driven merge rules is in [docs/research/critical-rationalism.md](docs/research/critical-rationalism.md).

## License

[MIT](LICENSE)
