set shell := ["bash", "-euo", "pipefail", "-c"]

export UV_LINK_MODE := "copy"

default:
    @just --list --unsorted

tier0_gates := "lint types leaks metrics validate parse-workflow parse-adapters"
tier1_gates := "test conformance-self-test lowered-smoke bite"

test_shards := "4"
shard := env_var_or_default("SHARD", "1")
shards := env_var_or_default("SHARDS", "1")
ratchet_bin := env_var_or_default("RATCHET_BIN", justfile_directory() + "/target/release/ratchet")

configured_jobs := `git config --get ratchet.jobs 2>/dev/null || true`
workers := env_var_or_default("RATCHET_JOBS", if configured_jobs == "" { "auto" } else { configured_jobs })

ratchet-bin:
    @test -x "{{ratchet_bin}}" || cargo build --release --locked --bin ratchet

tier0: sync ratchet-bin
    "{{ratchet_bin}}" ci budget tier0 --over report --report .ratchet/timing.jsonl -- bash -euo pipefail -c 'for g in {{tier0_gates}}; do just "$g"; done'

tier1: sync ratchet-bin
    "{{ratchet_bin}}" ci budget tier1 --over report --report .ratchet/timing.jsonl -- bash -euo pipefail -c 'for g in {{tier1_gates}}; do just "$g"; done'

check: sync ratchet-bin
    "{{ratchet_bin}}" ci budget check --over report --report .ratchet/timing.jsonl -- bash -euo pipefail -c 'for g in {{tier0_gates}} {{tier1_gates}}; do just "$g"; done'

check-fast: sync ratchet-bin
    "{{ratchet_bin}}" ci budget check-fast --over report --report .ratchet/timing.jsonl -- bash -euo pipefail -c 'for g in {{tier0_gates}} {{tier1_gates}}; do just "$g"; done'

sync:
    uv sync --locked

lint:
    uv run ruff check hooks/tests evals/first-hour
    uv run ruff format --check hooks/tests evals/first-hour
    if command -v shellcheck >/dev/null 2>&1; then shellcheck hooks/ratchet-hook.sh; fi

types:
    uv run ty check

leaks:
    python3 evals/first-hour/first_hour/leaks.py --root .

metrics: ratchet-bin
    "{{ratchet_bin}}" quality metrics --root .

validate:
    claude plugin validate .

parse-workflow:
    node --no-warnings scripts/parse-js.mjs workflow workflows/pipeline.js
    python3 -c 'import ast, pathlib; compile(pathlib.Path("workflows/pipeline.py").read_text(encoding="utf-8"), "workflows/pipeline.py", "exec", ast.PyCF_ALLOW_TOP_LEVEL_AWAIT)'

parse-adapters:
    node --no-warnings scripts/parse-js.mjs adapter adapters/pi/ratchet-guard.ts adapters/opencode/ratchet-guard.ts

test: ratchet-bin
    RATCHET_BIN="{{ratchet_bin}}" uv run pytest -n {{workers}} --dist worksteal --durations=10 --cov {{cov_report}} hooks/tests evals/first-hour/tests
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

conformance-self-test: ratchet-bin
    #!/usr/bin/env bash
    set -euo pipefail
    "{{ratchet_bin}}" self-check
    "{{ratchet_bin}}" gate pins --root .
    dir="$(mktemp -d)"
    trap 'rm -rf "$dir"' EXIT
    git -C "$dir" init -q -b main
    git -C "$dir" config user.email t@example.invalid
    git -C "$dir" config user.name t
    printf 'Load `ratchet:method` before any work.\n' > "$dir/AGENTS.md"
    git -C "$dir" add -A
    git -C "$dir" commit -q -m 'feat(core): seed'
    "{{ratchet_bin}}" adopt --repo "$dir" --apply
    "{{ratchet_bin}}" conformance --root "$dir"

bite: ratchet-bin
    "{{ratchet_bin}}" bite --self

lowered-smoke: ratchet-bin
    #!/usr/bin/env bash
    set -euo pipefail
    "{{ratchet_bin}}" gate ratchet-lowered --root .
    dir="$(mktemp -d)"
    trap 'rm -rf "$dir"' EXIT
    git -C "$dir" init -q -b main
    git -C "$dir" config user.email t@example.invalid
    git -C "$dir" config user.name t
    mkdir -p "$dir/quality"
    printf '[coverage]\nlines = 80\n' > "$dir/quality/thresholds.toml"
    git -C "$dir" add -A
    git -C "$dir" commit -q -m 'feat(core): seed thresholds'
    "{{ratchet_bin}}" gate ratchet-lowered --root "$dir" --base HEAD
    printf '[coverage]\nlines = 70\n' > "$dir/quality/thresholds.toml"
    if "{{ratchet_bin}}" gate ratchet-lowered --root "$dir" --base HEAD >/dev/null 2>&1; then
        echo "lowered-smoke: ratchet-lowered failed to bite on lowered threshold" >&2
        exit 1
    fi
    echo "lowered-smoke: green (bites on lowered threshold)"

rust-lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

rust-test:
    tmp="$(mktemp -d)" && trap 'rm -rf "$tmp"' EXIT && RATCHET_CACHE_DIR="$tmp" cargo test --workspace

rust-cov:
    tmp="$(mktemp -d)" && trap 'rm -rf "$tmp"' EXIT && RATCHET_CACHE_DIR="$tmp" cargo llvm-cov --workspace --fail-under-lines 100 --show-missing-lines

rust-build:
    cargo build --release --locked --bin ratchet

first-hour plugin dir *flags:
    uv run evals/first-hour/run.py run --plugin {{plugin}} --dir {{dir}} {{flags}}

first-hour-matrix plugin dir *flags:
    uv run evals/first-hour/run.py matrix --plugin {{plugin}} --dir {{dir}} {{flags}}

budget key *flags: ratchet-bin
    cmd=("{{ratchet_bin}}" ci budget {{key}} --report .ratchet/timing.jsonl {{flags}}); case " {{flags}} " in *" --set "*|*" --set="*|*" -- "*) ;; *) cmd+=(-- just {{key}}) ;; esac; "${cmd[@]}"
