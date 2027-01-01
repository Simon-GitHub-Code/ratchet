# Binding

This repository holds the Ratchet plugin itself and dogfoods the method's tiered gates, wall-clock ceilings, and `already_proven` CI skip without locking plugin development paths in `guards/manifest.toml`.

- Default branch: `main`
- Entry points: `just tier0`, `just tier1`, `just check`, `just check-fast`

## Gates

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| lint and formatting | ruff | 0 | `pyproject.toml` | `just lint` |
| static types | ty | 0 | `pyproject.toml` | `just types` |
| stack leaks | leaks | 0 | `evals/first-hour/first_hour/leaks.py` | `just leaks` |
| plugin manifest validation | claude plugin validate | 0 | `.claude-plugin/plugin.json` | `just validate` |
| workflow syntax | parse-js and python compile | 0 | `workflows/` | `just parse-workflow` |
| adapter syntax | parse-js | 0 | `adapters/` | `just parse-adapters` |
| test suite and 100% branch coverage | pytest | 1 | `pyproject.toml` | `just test` |
| template conformance self-test | conformance | 1 | `ratchet conformance` | `just conformance-self-test` |
| threshold lowering check | lowered | 1 | `quality/thresholds.toml` | `just lowered-smoke` |
| shipped gate bite proof | bite | 1 | `ratchet bite --self` | `just bite` |
| Rust lint and formatting | cargo fmt and clippy | 0 | `Cargo.toml` | `just rust-lint` |
| Rust unit and CLI tests | cargo test | 1 | `Cargo.toml` | `just rust-test` |
| Rust line coverage | cargo llvm-cov | 1 | 100% lines | `just rust-cov` |

## Speed

- Shards: 12
- Wide: `test`
- Ceilings: `quality/thresholds.toml`
