set shell := ["bash", "-euo", "pipefail", "-c"]

export UV_LINK_MODE := "copy"

default:
    @just --list --unsorted

tier0_gates := "lint types leaks validate parse-workflow parse-adapters"
tier1_gates := "test conformance-self-test lowered-smoke bite"

test_shards := "12"
shard := env_var_or_default("SHARD", "1")
shards := env_var_or_default("SHARDS", "1")
parallel := "python3 scripts/parallel.py --runner '" + just_executable() + "' --report .ratchet/timing.jsonl --wide test"

configured_jobs := `git config --get ratchet.jobs 2>/dev/null || true`
workers := env_var_or_default("RATCHET_JOBS", if configured_jobs == "" { "auto" } else { configured_jobs })

tier0: sync
    python3 scripts/budget.py tier0 --over report --report .ratchet/timing.jsonl -- {{parallel}} -- {{tier0_gates}}

tier1: sync
    python3 scripts/budget.py tier1 --over report --report .ratchet/timing.jsonl -- {{parallel}} -- {{tier1_gates}}

check: sync
    python3 scripts/budget.py check --over report --report .ratchet/timing.jsonl -- {{parallel}} --first {{tier0_gates}} -- {{tier0_gates}} {{tier1_gates}}

check-fast: sync
    python3 scripts/budget.py check-fast --over report --report .ratchet/timing.jsonl -- {{parallel}} --fail-fast --first {{tier0_gates}} -- {{tier0_gates}} {{tier1_gates}}

sync:
    uv sync --locked

lint:
    uv run ruff check hooks scripts evals/first-hour
    uv run ruff format --check hooks scripts evals/first-hour

types:
    uv run ty check

leaks:
    python3 evals/first-hour/first_hour/leaks.py --root .

validate:
    claude plugin validate .

parse-workflow:
    node --no-warnings scripts/parse-js.mjs workflow workflows/pipeline.js
    python3 -c 'import ast, pathlib; compile(pathlib.Path("workflows/pipeline.py").read_text(encoding="utf-8"), "workflows/pipeline.py", "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT)'

parse-adapters:
    node --no-warnings scripts/parse-js.mjs adapter adapters/pi/ratchet-guard.ts adapters/opencode/ratchet-guard.ts

test:
    uv run pytest -n {{workers}} --dist worksteal --durations=10 --cov {{cov_report}} hooks/tests evals/first-hour/tests
    {{cov_keep}}

cov_report := if shards == "1" { "--cov-report=term-missing:skip-covered" } else { "--cov-report= --cov-fail-under=0" }
cov_keep := if shards == "1" { "true" } else { "mv .coverage coverage-shard-" + shard + ".data" }

coverage-combine: sync
    uv run coverage combine coverage-shards/*.data
    uv run coverage report --skip-covered

shard-check: sync
    #!/usr/bin/env bash
    set -euo pipefail
    dir="$(mktemp -d)"
    trap 'rm -rf "$dir"' EXIT
    export DIR="$dir"
    export TOTAL="{{test_shards}}"
    collect_one() {
        local out="$1"
        uv run pytest --collect-only -p no:randomly hooks/tests evals/first-hour/tests | grep '::' | sort > "$out"
    }
    export -f collect_one
    jobs="$(nproc 2>/dev/null || echo 4)"
    seq 0 "{{test_shards}}" | xargs -P "$jobs" -I {} bash -euo pipefail -c '
        n="$1"
        if [ "$n" = "0" ]; then
            collect_one "$DIR/all"
        else
            SHARD="$n" SHARDS="$TOTAL" collect_one "$DIR/$n"
        fi
    ' _ {}
    : > "$dir/union"
    for n in $(seq 1 {{test_shards}}); do
        echo "shard $n: $(wc -l < "$dir/$n") tests"
        cat "$dir/$n" >> "$dir/union"
    done
    echo "whole suite: $(wc -l < "$dir/all") tests"
    sort "$dir/union" | diff "$dir/all" - > "$dir/diff" || { echo "the shards do not partition the suite (< left out, > run twice):"; cat "$dir/diff"; exit 1; }

conformance-self-test:
    python3 scripts/conformance.py --self-test

bite:
    python3 scripts/bite.py

lowered-smoke:
    python3 scripts/lowered.py

rust-lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

rust-test:
    cargo test --workspace

rust-cov:
    cargo llvm-cov --workspace --fail-under-lines 100 --show-missing-lines

rust-build:
    cargo build --release --locked --bin ratchet

first-hour plugin dir *flags:
    uv run evals/first-hour/run.py run --plugin {{plugin}} --dir {{dir}} {{flags}}

first-hour-matrix plugin dir *flags:
    uv run evals/first-hour/run.py matrix --plugin {{plugin}} --dir {{dir}} {{flags}}

budget key *flags:
    cmd=(python3 scripts/budget.py {{key}} --report .ratchet/timing.jsonl {{flags}}); case " {{flags}} " in *" --set "*|*" --set="*|*" -- "*) ;; *) cmd+=(-- just {{key}}) ;; esac; "${cmd[@]}"
