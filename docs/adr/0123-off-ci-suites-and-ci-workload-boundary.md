# 0123: Off-CI suites and the shared-CI workload boundary

## Status

Accepted.

## Context

Ratchet's tier ladder previously offered only `tier0`, `tier1` (every PR on shared CI runners), `tier2` (every merge to the default branch and nightly, still on shared CI runners), `weekly`, and `advisory`. Even `performance budget` (`just perf`) and `load` (`just load`) sat in Tier 2 (`deep.yml`).

In live production use on `morpheus`, when feature tickets carried scale or latency acceptance criteria (such as ingesting or walking 100,000 rows under a wall-clock target), agents had no first-class automated home outside CI. They placed 100,000-row integration tests and wall-clock `Instant::now()` assertions directly inside the default Tier 1 `suite`. On 2-vCPU, 7 GiB shared GitHub-hosted runners running unoptimized debug + coverage builds:

- Tier 1 `suite` exceeded the 360-second loop budget (`373s–431s`) on unrelated PRs.
- The same scale workloads multiplied across `test-stability-changed` (`3x`), `mutation-changed`, and `bite` / `bite-all`, causing runner OOM kills and multi-run PR thrash.
- Wall-clock assertions measured debug instrumentation and noisy-neighbor jitter rather than production performance.

We considered enforcing a hard per-test duration ceiling (e.g., failing Tier 1 if any single test exceeds 15 seconds) alongside an off-CI section. We rejected hard per-test duration caps because they trigger the same Goodhart's Law distortion as tight line-count cliffs (ADR 0120): agents split cohesive integration tests into artificial fragments or weaken assertions to stay under an arbitrary clock cliff on jittery runners.

## Decision

1. **Define the shared-CI workload boundary by runner physics and signal validity:**
   - **Fits shared CI (`tier0`, `tier1`, `tier2`):**
     - Correctness and seam proofs at small scale (parameterize chunk sizes, batch counts, and parallel thresholds so every branch and concurrency seam runs in milliseconds without production volume).
     - Hardware-independent performance and resource proxies: `load-smoke` (seconds of concurrency checking zero errors only, never latency), `query-plans` (`EXPLAIN` index shape), `resource-bounds` (algorithmic / depth / instruction caps), bundle size, and deterministic query or allocation counts.
     - Thorough correctness checks in Tier 2 (`mutation`, `api-deep`, `fuzz`, `symbolic`, `sanitizers`, `test-stability`, thin `e2e`, `formal`, `reproducible`, `a11y`, `dast`, `pentest`, `bite-all`).
   - **Must stay off shared CI (`## Off-CI suites`, runnable via `just`, never in `ci.yml` or `deep.yml`):**
     - Production-volume and scale benchmarks (for example, 100k-row uploads, multi-gigabyte fixtures, or full dataset migrations).
     - Wall-clock latency or throughput SLAs (`elapsed < Ns`, p95/p99 targets) that require release/optimized builds and quiet, controlled hardware.
     - Long soak, stress, chaos, GPU/hardware-bound, or live third-party API suites.

2. **Make `## Off-CI suites` a mandatory section of `docs/process/binding.md`:**
   - Every repository declares either its off-CI suites table (`Suite | Entry point | Why off-CI | Excluded from CI by`) or an explicit `none: <reason>` row.
   - `conformance` enforces structurally (without any hard per-test duration cliff):
     - Every declared off-CI entry point (`just <recipe>`) is defined in the `justfile` so it remains one-command runnable locally or on dedicated hardware.
     - No declared off-CI recipe appears in any CI tier list variable (`tier0_gates`, `tier0_tree_gates`, `tier0_staged_gates`, `tier1_gates`, `tier2_gates`, `push_gates`, `tier1_sharded`, `tier2_sharded`), is reached by `tier0`/`tier1`/`tier2`, or is invoked by `.github/workflows/ci.yml` or `.github/workflows/deep.yml`.

3. **Move hardware-dependent `perf` and `load` to `off-ci` by default:**
   - In the adoption templates (`docs/process/binding.md` and `justfile`), `performance budget` (`just perf`) and `load` (`just load`) default to Tier `off-ci` and are excluded from `tier2_gates` (while keeping their `just perf` and `just load` recipes).
   - A repository may run bound `perf` or `load` in Tier 2 only when `## Speed` explicitly declares a dedicated `- Benchmark runner: <runner>` (not `none:` and not a placeholder); otherwise `conformance` fails and directs the repository to move `perf` / `load` to `off-ci` and `## Off-CI suites` or declare a dedicated benchmark runner.
   - Hardware-independent performance checks (`load-smoke`, `query-plans`, `resource-bounds`, bundle-size or deterministic operation-count budgets) remain in Tier 1 / Tier 2.

4. **Catch smuggled benchmarks in planning and review instead of via hard per-test clocks:**
   - `/ratchet:conjecture` and `/ratchet:feature` split scale or latency acceptance criteria into a small-scale CI seam proof plus an off-CI release-mode benchmark verified with `pstack:benchmark-checklist`.
   - The `critic` and `review` rubric flags production-volume fixtures, wall-clock SLA assertions, and release-mode benchmarks placed inside CI suites.

## Consequences

- Shared PR and `deep` CI runners stay reserved for deterministic, hardware-independent correctness and structural proofs.
- Heavy scale, latency, soak, and hardware suites remain first-class, versioned, one-command `just` recipes without backing up CI or requiring ad-hoc shell commands.
- No per-test duration cliff exists to induce test-splitting or assertion-weakening golf.
- Existing repositories upgrading via `scripts/upgrade.py --apply` receive the `## Off-CI suites` section automatically and only need to fill either their off-CI rows or `none: <reason>`.

## Refutation criteria

This decision is wrong and should be revisited if:

- Repositories routinely bypass `## Off-CI suites` by hiding multi-minute scale or wall-clock benchmarks inside Tier 1 tests even with planning and critic enforcement, proving structural exclusion alone is insufficient.
- Moving `perf` and `load` to `off-ci` by default causes performance regressions to ship unnoticed because teams never run `just perf` / `just load` before releases and do not adopt deterministic CI proxies.
