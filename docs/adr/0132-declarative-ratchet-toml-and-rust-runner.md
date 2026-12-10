---
status: accepted
---
# Declarative `ratchet.toml` schema, native Rust core runner, and smooth upgrade migration

Amends ADR 0128.

Adopted repositories previously scattered project binding configuration across four files (`docs/process/binding.md`, `justfile`, `quality/thresholds.toml`, and `guards/manifest.toml`) and depended on `just` plus Python orchestration scripts for every gate run, audit, doctor check, status report, and dispute record. Keeping all four formats in sync increased adoption boilerplate and prevented a single zero-dependency binary from validating and running the full method workflow natively.

## Decision

1. **Introduce a typed, schema-validated `ratchet.toml` (`schema_version = 1`) parsed by a zero-dependency Rust TOML parser (`crates/ratchet-core/src/toml.rs`, `crates/ratchet-core/src/config.rs`).**
   - Support `[project]`, `[architecture]` + `[[architecture.part]]`, `[[gate]]`, `[ceilings]` (`per_gate`, `thresholds`), `[[guard]]`, `[[suite]]`, `[[formal]]`, `[opt_ins]`, and a passthrough `[companions]` section so companion configuration parses without unknown-section errors.
   - Validate schema version, lifecycle (`draft | deployed`), merge policy (`agent | owner`), unique names, valid gate/suite tiers (`0 | 1 | 2 | off-ci`), non-negative ceilings, guard modes (`deny | additive | immutable`), and architecture `depends_on` references.
   - Provide deterministic `to_toml()` serialization and a read-only `render_binding_md()` Markdown view emitted by `ratchet docs`.
2. **Implement the native Rust core runner and CLI subcommands in `crates/ratchet-core/src/runner.rs`, `crates/ratchet-core/src/migrate.rs`, and `crates/ratchet-cli/src/lib.rs`.**
   - Ship `check`, `check-push`, `check-deep`, `bite`, `merge-ready`, `watch-ci`, `next`, `audit`, `doctor`, `status`, `dispute`, `docs`, and `migrate` directly in the zero-dependency `ratchet` binary alongside existing `hook`, `version`, and `self-check` commands.
   - Keep `ratchet.toml` strictly additive until `v1.0.0`: existing Python-adopted repositories using `docs/process/binding.md`, `justfile`, `quality/thresholds.toml`, and `guards/manifest.toml` continue working unchanged.
3. **Provide a smooth, zero-data-loss migration path via both `ratchet migrate --apply` and `scripts/upgrade.py --apply --to-toml`.**
   - Implement `scripts/migrate_toml.py` (stdlib-only) to delegate to the compiled `ratchet migrate` binary when present and fall back to an equivalent pure-Python converter offline.
   - Preserve 100% of legacy thresholds, ceilings, guard paths, gates, architecture parts, suites, formal verification entries, and `quality/bites.toml` proofs without modifying or deleting legacy files.

## Refutation criterion

This decision is wrong if:

- migrating a multi-stack adopted repository drops any gate, guard path, threshold, ceiling, or `quality/bites.toml` proof,
- `ratchet check` or `ratchet audit` fails on a freshly migrated multi-stack repository whose legacy gates pass,
- Rust workspace line coverage drops below 100% on `rustc 1.99.1` or `1.100.1`, or Python statement/branch coverage drops below 100%,
- external runtime dependencies are introduced into any Rust crate or shipped Python script, or
- default `scripts/upgrade.py` behavior breaks for existing Python-adopted repositories without `--to-toml`.

## Considered options

- **Require immediate cutover from `docs/process/binding.md` and `justfile` to `ratchet.toml`.** Rejected: breaking existing adopted repositories before `v1.0.0` would disrupt upgrades; keeping `ratchet.toml` additive and providing `ratchet docs` plus `--to-toml` enables gradual adoption.
- **Depend on external TOML/serde/clap crates in Rust.** Rejected: violates Ratchet's zero-dependency invariant and increases supply-chain and binary-size overhead.
- **Embed migration logic directly inside `scripts/upgrade.py`.** Rejected: isolating migration in `scripts/migrate_toml.py` with a minimal `--to-toml` branch in `scripts/upgrade.py` keeps the upgrade engine decoupled and minimizes merge conflicts.
