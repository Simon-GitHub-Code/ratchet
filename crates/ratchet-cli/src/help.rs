use std::fmt::Write as _;

pub type Entry = (&'static str, &'static str, &'static str);

const CHECK_FLAGS: &str = "[--tier <0|1|2>] [--gate <n>] [--gates <csv>] [--changed <csv>] [--runner <bin>] [--report <p>] [--jobs <n>] [--first <g...>] [--serial <g...>] [--alone <g...>] [--wide <g...>] [--budget <s|loop>] [--partial] [--root <d>] [--fail-fast] [--verdict-shadow] [--verbose] [--daemon|--no-daemon] [--socket <p>] [--json] [-- <recipes...>]";

pub const ENTRIES: &[Entry] = &[
    (
        "hook",
        "<pre-tool|post-tool|stop|session-start|subagent-start> [--format <auto|claude|antigravity|codex|grok|pi|opencode|v2>]",
        "Run the guard hook for an event, reading the tool call JSON from stdin",
    ),
    (
        "check",
        CHECK_FLAGS,
        "Run the configured gates (Tier 0 and Tier 1 by default)",
    ),
    (
        "check-push",
        CHECK_FLAGS,
        "Run the Tier 0 and Tier 1 pre-push gates",
    ),
    ("check-deep", CHECK_FLAGS, "Run the Tier 2 deep gates"),
    (
        "bite",
        "[--self] [--changed] [--only-changed] [--base <ref>] [--verdict-shadow] [--no-cache] [--cache-dir <d>] [--gate <n>...] [--root <d>] [--jobs <n>] [--limit <n>] [--shard <k/n>] [--shard-check [n]] [--check-plantable] [--pull-request-gates] [--timing <p>] [--merge-timing <d> --out <p>] [--list] [gates...]",
        "Run or list the quality/bites.toml proofs that each gate bites on its planted fault",
    ),
    (
        "merge-ready",
        "[record] [--root <d>] [--base <r>] [--head <r>] [--target <b>] [--current] [--tier1 <s>] [--tier2 <s>|--deep <p|s>] [--pr-tier2 <s>] [--fixes-tier2] [--report <p>] [--attestation <p>] [--attestation-pubkey <p|hex>] [--attestation-dir <d>] [--require-attestation] [--json]",
        "Check merge policy, guard paths, records, and review attestation for a change",
    ),
    (
        "merge-ready record",
        "[--root <d>] [--base <r>] [--head <r>]",
        "Read a verdict JSON object from stdin, stamp HEAD's tree, and write docs/features/<slug>/verdict.json",
    ),
    (
        "attest",
        "<keygen|review-sign|generate|verify|report> [args...]",
        "Manage out-of-band review attestations and assurance certificates",
    ),
    (
        "attest keygen",
        "[--dir <d>] [--key <p>] [--pubkey <p>] [--force] [--json]",
        "Generate an Ed25519 attestation signing key pair",
    ),
    (
        "attest review-sign",
        "[--repo <owner/name>] [--repo-dir <d>] [--pr <n>] [--head <sha>] [--commit <sha>] [--tree <sha>] [--subject <s>] [--verdict <v>] [--identity <id>] [--issuer <s>] [--issued-at <t>] [--scheme <s>] [--workflow-ref <r>] [--dir <d>] [--key <p>] [--key-id <id>] [--output <p>] [--verify] [--quiet] [--json]",
        "Sign an out-of-band review verdict for a pull request head",
    ),
    (
        "attest generate",
        "<artifact> [--repo <d>] [--commit <sha>] [--tree <sha>] [--subject <s>] [--issuer <s>] [--issued-at <t>] [--scheme <s>] [--workflow-ref <r>] [--report <p>] [--metrics <p>] [--security-scan <p>] [--review-attestation <p>] [--key <p>] [--key-id <id>] [--output <p>] [--json]",
        "Generate a signed assurance certificate bundle for an artifact",
    ),
    (
        "attest verify",
        "<artifact> <bundle> [--pubkey <p>] [--review-pubkey <p>] [--repo <d>] [--expected-issuer <s>] [--expected-subject <s>] [--json]",
        "Verify an assurance certificate bundle against its artifact",
    ),
    (
        "attest report",
        "<bundle> [--output <p>]",
        "Render an assurance certificate bundle as a readable report",
    ),
    (
        "watch-ci",
        "[--branch <b>] [--repo <r>]",
        "Inspect or watch CI runs via gh",
    ),
    (
        "ci",
        "<subcommand> [args...]",
        "Run CI orchestration helpers",
    ),
    (
        "ci jobs",
        "[--deep] [--previous-deep <green|red|none>] [--output <path>] [--run <job>] [--jobs <n>] [--report <jsonl>] [--runner <cmd>] [--root <dir>]",
        "Emit GitHub Actions matrix outputs from justfile/ratchet.toml or execute a job group",
    ),
    (
        "ci budget",
        "<key> [--tier <tier>] [--over <block|report|fail>] [--report <jsonl>] [--file <toml>] [--work <count>...] [--set [headroom]] [--root <dir>] [-- <cmd...>]",
        "Time a command against ceilings, record timing JSONL, or set ceiling from 5+ green runs",
    ),
    (
        "ci forge-runs",
        "<tier1|deep|ci|speaks|loop> [args...]",
        "Evaluate GitHub Actions runs JSON (default-branch status, deep verdict/answer, PR ci, speaks, loop)",
    ),
    (
        "ci forge-runs tier1",
        "[--repository <owner/name>] [--tip <sha>] [--answer <p>] [--root <dir>]",
        "Print green, red or none for the ci.yml push runs nearest the default branch's tip (runs JSON on stdin)",
    ),
    (
        "ci forge-runs deep",
        "[--repository <owner/name>] [--tip <sha>] [--answer <p>] [--root <dir>]",
        "Print green, red or none for the deep.yml runs nearest the default branch's tip, or write the merge judge's answer with --answer (runs JSON on stdin)",
    ),
    (
        "ci forge-runs ci",
        "[--repository <owner/name>] [--branch <b>] [--sha <sha>] [--base <b>] [--number <n>] [--events <p>] [--pulls <p>] [--report <p>]",
        "Print green when the newest ci.yml run on the head tested this pull request against its base (runs JSON on stdin)",
    ),
    (
        "ci forge-runs speaks",
        "[--repository <owner/name>] [--commit <sha>] [--tip <sha>] [--state <s>] [--root <dir>]",
        "Print the default-branch merges the deep run that checked out a commit speaks for (runs JSON on stdin)",
    ),
    (
        "ci forge-runs loop",
        "[--workflow <name>] [--jobs <p>] [--jobs-status <p>] [--artifacts <p>] [--place <p>] [--report <p>] [--root <dir>]",
        "Evaluate a CI run against the loop budget (jobs JSON on stdin or --jobs)",
    ),
    (
        "ci already-proven",
        "<record|select|judge> [args...]",
        "Record, select, or judge already-proven PR runs for merge commits",
    ),
    (
        "ci already-proven record",
        "[--head <sha>] [--out <p>] [--root <dir>]",
        "Record the tree a green PR run proved",
    ),
    (
        "ci already-proven select",
        "[--repository <owner/name>] [--head <sha>] [--base-branch <b>] [--runs <p>] [--attempt <n>] [--max-age <secs>] [--now <t>] [--output <p>] [--root <dir>]",
        "Select the PR run that already proved a merge commit's tree",
    ),
    (
        "ci already-proven judge",
        "[--repository <owner/name>] [--head <sha>] [--run <id>] [--attempt <n>] [--proven <p>] [--timings <p>] [--max-age <secs>] [--now <t>] [--output <p>] [--root <dir>]",
        "Judge whether a selected PR run still proves the merge commit",
    ),
    (
        "ci cache-restore",
        "[--root <dir>] [--report <jsonl>] [--hit <true|false|>] [--] [paths...]",
        "Measure restored cache bytes and record cache-restore timing JSONL",
    ),
    (
        "ci gate-cache",
        "--key <k> [--root <dir>] [--cache-dir <dir>] [--report <jsonl>] [--input <spec>...] [--env <var>...] [--version-cmd <cmd>...] [--tool <spec>...] [--required-output <p>...] [--write-ok <p>] [--verdict-shadow] -- <cmd...>",
        "Cache green gate outputs by input file digests, env vars, and tool versions",
    ),
    (
        "ci report",
        "<name> [--reader <recipe>] [--produce <cmd>] [--path <p>] [--reuse-tree] [--input <glob>...] [--root <dir>]",
        "Coordinate single-run shared report production with file locking",
    ),
    (
        "ci red-gates",
        "<logfile> [--lines <n>]",
        "Extract failing gates from a parallel runner log or timing JSONL",
    ),
    (
        "ci changed",
        "[--root <dir>] -- <cmd...>",
        "Resolve merge base against default branch, substitute {base}, and execute command",
    ),
    (
        "ci with-service",
        "--boot <cmd> --ready <url> [--timeout <secs>] [--graceful <secs>] [--signal-after <secs>] [--listens <spec>] [--env <k=v>...] [--refuses <name[=val]>...] [--root <dir>] [-- <cmd...>]",
        "Boot a service in its own process group, wait for readiness, run probe, and tear down cleanly",
    ),
    (
        "ci plan",
        "[--root <d>] [--base <r>] [--head <r>] [--target-seconds <n>] [--max-shards <n>] [--mutation-max-shards <n>] [--bite-max-shards <n>] [--json]",
        "Emit dynamic CI scope flags and work-unit-sized shard matrices",
    ),
    (
        "ci schedule-gate",
        "--sha <sha> [--runs <path>] [--json]",
        "Skip unchanged green scheduled SHAs, fail fast on red, and emit prev_good_sha",
    ),
    ("next", "", "Recommend the single next repository action"),
    (
        "audit",
        "[--root <d>] [--json]",
        "Validate ratchet.toml, guards, and bites",
    ),
    (
        "conformance",
        "[--root <d>] [--incidents] [--json]",
        "Audit method conformance, bites, workflows, and incidents",
    ),
    (
        "triggers",
        "[--root <d>] [--base <r>] [--count] [--reviews] [--json]",
        "Scan repository code:* capability triggers or owed architecture reviews",
    ),
    (
        "owed",
        "[--root <d>] [--fill-first] [--comments] [--json]",
        "Inspect and prioritize the quality/owed.toml ledger",
    ),
    (
        "upgrade",
        "[--root <d>] [--apply] [--record-owed] [--version <v>] [--ref <sha>] [--json]",
        "Upgrade Ratchet pins, workflows, and fail-closed verification checks (opt-in --record-owed)",
    ),
    (
        "doctor",
        "[--root <d>] [--repair-pins] [--prune-pins] [--repair-locks] [--json]",
        "Check environment and configuration health",
    ),
    (
        "status",
        "[--json]",
        "Show concise repository ratchet status",
    ),
    (
        "dispute",
        "[--list | --new <slug> --reason <text>]",
        "List or create dispute records",
    ),
    (
        "docs",
        "[--write]",
        "Render read-only binding.md from ratchet.toml",
    ),
    (
        "adopt",
        "[--repo <d>] [--registry <d>] [--pack <id>] [--coverage <pct>] [--max-cyclomatic <n>] [--test-count <n>] [--shadow] [--apply] [--force] [--json]",
        "Adopt the Instant Floor or Shadow Mode",
    ),
    (
        "shadow-report",
        "[--repo <d>] [--since-commits <n>] [--eval] [--json]",
        "Aggregate the local shadow-mode report",
    ),
    (
        "enforce",
        "[--repo <d>] [--branch <b>] [--apply] [--dry-run] [--open-pr] [--json]",
        "Flip shadow mode to enforced Ratchet",
    ),
    (
        "restack",
        "[--onto <ref>] [--remote <name>] [--push] [--dry-run] [--json]",
        "Safely rebase a non-default stack branch with lease verification",
    ),
    (
        "explain",
        "[<topic> | --list] [--json]",
        "Explain a built-in gate, guard rule, concept, or local dispute",
    ),
    (
        "render",
        "[--write|--check] [--root <d>] [--json]",
        "Render or verify docs/process/binding.md and .claude/settings.json from ratchet.toml",
    ),
    (
        "safeguard",
        "[--repo <d>] [--registry <d>] [--pack <id>] [--trigger <t>] [--apply] [--json]",
        "Materialize owed safeguards",
    ),
    (
        "migrate",
        "[--apply] [--from <d>] [--output <p>]",
        "Migrate legacy files to ratchet.toml",
    ),
    (
        "pack",
        "<list|verify|detect|sign|triggers> [args...]",
        "Manage and verify Signed Stack Packs",
    ),
    (
        "pack list",
        "[--registry <d>] [--json]",
        "List the verified packs in a registry",
    ),
    (
        "pack verify",
        "<pack-dir|pack-id> [--registry <d>] [--pubkey <p>]",
        "Verify a pack's signature",
    ),
    (
        "pack detect",
        "[--repo <d>] [--registry <d>] [--json]",
        "Detect the packs that match a repository",
    ),
    (
        "pack sign",
        "<pack-dir> --key <p> [--key-id <id>] [--registry <d>]",
        "Sign a pack and update the registry",
    ),
    (
        "pack triggers",
        "<pack-id> [--json]",
        "List the built-in high-assurance verification triggers for a stack pack",
    ),
    (
        "formal",
        "<init|audit|check|trace|dst|trace-check|policy|refine|conservation> [args...]",
        "Run executable formal verification and DST",
    ),
    (
        "formal init",
        "[--name <n>] [--backend <b>] [--force] [--json]",
        "Scaffold a formal model and manifest",
    ),
    (
        "formal audit",
        "[--root <d>] [--manifest <p>] [--json] [paths...]",
        "Run Tier-0 static anti-tautology and mirror-sync checks on formal models",
    ),
    (
        "formal check",
        "[--root <d>] [--manifest <p>] [--model <n>|--only <n>] [--prover-cmd <cmd>] [--seed <s>] [--model-bites-only] [--allow-bounded] [--trace-out <p>] [--no-cache] [--prove-bite] [--json]",
        "Model-check the manifest's formal models",
    ),
    (
        "formal trace",
        "--input <p> [--out-test <p>] [--lang <l>] [--json]",
        "Render a counterexample trace as a statechart and regression test stub",
    ),
    (
        "formal dst",
        "[--root <d>] [--cmd <cmd>] [--seeds <n|a..b>] [--seed <u64>] [--seed-env <v>] [--swarm-mask-env <v>] [--step-limit <n>] [--reach-site <kind:name>...] [--replay <rt1_tok>] [--require-diversity] [--builtin-demo] [--scenario <n>] [--inject-bug] [--trace-out <p>] [--json]",
        "Run deterministic simulation testing scenarios",
    ),
    (
        "formal trace-check",
        "--spec <p> --trace <p> [--out-mermaid <p>] [--json]",
        "Check a recorded trace against a state-machine spec",
    ),
    (
        "formal policy",
        "--spec <p> [--compare <p>] [--smt-out <p>] [--solver-cmd <cmd>] [--json]",
        "Check an authorization policy spec, optionally against another",
    ),
    (
        "formal refine",
        "--spec <p> [--impl-cmd <cmd>] [--allow-self-model] [--seeds <n>] [--seed <u64>] [--steps <n>] [--inject-drift <action>] [--out-test <p>] [--lang <l>] [--json]",
        "Check that an implementation refines a state-machine spec",
    ),
    (
        "formal conservation",
        "--spec <p> --tx <p> [--json]",
        "Check that transactions conserve the spec's quantities",
    ),
    (
        "quality",
        "<subcommand> [args...]",
        "Run metrics, reachability, encapsulation, hazards, purity, coverage, mutation, high-assurance, holdout, and eval engines",
    ),
    (
        "quality metrics",
        "[--root <d>] [--include-tests] [--report-only] [--max-cognitive <n>] [--max-cyclomatic <n>] [--max-halstead-volume <f>] [--max-halstead-difficulty <f>] [--max-halstead-bugs <f>] [--max-halstead-effort <f>] [--max-nesting <n>] [--max-params <n>] [--max-lcom4 <n>] [--max-fanout <n>] [--json] [paths...]",
        "Measure Cyclomatic, Cognitive, Halstead, LCOM4 cohesion, nesting, and fan-out metrics on product code",
    ),
    (
        "quality hotspot-complexity",
        "[--root <d>] [--base <r>] [--top <n>] [--window <n>] [--min-commits <n>] [--min-complexity <n>] [--json] [files...]",
        "Rank complexity hotspots by commit churn multiplied by cognitive complexity",
    ),
    (
        "quality diff-clones",
        "[--root <d>] [--base <r>] [--min-tokens <n>] [--json] [paths...]",
        "Detect duplicated code blocks introduced in changed product files",
    ),
    (
        "quality diff-coverage",
        "[--root <d>] [--base <r>] [--report <p>...] [--min-pct <f>] [--files <p...>] [--ignore-rust-try-regions] [--no-branches] [--json] [files...]",
        "Enforce hunk-scoped diff coverage against LLVM/LCOV/Cobertura reports",
    ),
    (
        "quality cov-rust",
        "[--root <d>] [--json-report <p>...] [--lcov <p>...] [--io-try-branch-mode] [--io-crate <n>...] [--min-line <f>] [--min-branch <f>] [--changed <p>...] [--json]",
        "Merge LLVM-cov JSON and LCOV reports with optional Try::branch discounting and affected-test batching",
    ),
    (
        "quality mutants-catalog",
        "[--root <d>] [--catalog <tsv>] [--build-cmd <cmd>] [--json]",
        "Verify curated semantic mutants from quality/mutants.tsv (KILLED, SURVIVED, STALE, UNCOMPILABLE)",
    ),
    (
        "quality ts-mutants",
        "[--root <d>] --file <p>... [--no-filter-cosmetic] [--json]",
        "Plan and execute hunk-scoped JS/TS semantic boundary mutants via vitest --related",
    ),
    (
        "quality mutate-hunks",
        "[--root <d>] [--base <r>] [--include-paired-tests] [--glob <g>...] [--exclude <g>...] [--shard <k/n>] [--min-per-shard <n>] [--out-diff <p>] [--out-ranges <p>] [--outcomes <p>] [--mutants-bin <bin>] [--json] [items...]",
        "Plan or execute hunk-scoped mutation testing with 3-stage escalation",
    ),
    (
        "quality reachability",
        "[--root <d>] [--crate <n>...] [--entry-crate <n>...] [--facade <p|c>...] [--allow <sym>...] [--rustdoc-json <p>...] [--jobs <n>] [--no-cache] [--json]",
        "Verify every pub fn in configured crates reaches a non-test binary, route, CLI command, or public facade",
    ),
    (
        "quality rust-encapsulation",
        "[--root <d>] [--crate <n>...] [--validated-struct <n>...] [--check-facades] [--rustdoc-json <p>...] [--jobs <n>] [--no-cache] [--json]",
        "Verify types with try_new/parse forbid pub fields and raw #[derive(Deserialize)] via cone-cached rustdoc JSON",
    ),
    (
        "quality hazards",
        "[--root <d>] [--file <p>] [--min-expect-len <n>] [--json]",
        "Verify STPA UCA-* rows link to live AST symbols, boundary tests, and concrete quality/bites*.toml proofs",
    ),
    (
        "quality rust-purity",
        "[--root <d>] [--crate <n>...] [--target <triple>] [--cargo-bin <bin>] [--json]",
        "Verify pure/kernel Rust crates compile cleanly for wasm32-unknown-unknown",
    ),
    (
        "quality crate-disjoint",
        "[--root <d>] [--monitor <c>...] [--monitored <c>...] [--allow-shared <c>...] [--metadata <p>] [--json]",
        "Verify monitor crates share zero dependencies with monitored crates via cargo metadata",
    ),
    (
        "quality kernel-anchors",
        "[--root <d>] [--manifest <p>] [--json]",
        "Verify every declared anchor exists in Kernel, Reference, and Test AST locations",
    ),
    (
        "quality clean-room-oracle",
        "[--root <d>] [--script <p>...] [--guards <p>] [--allow-import <m>...] [--static-only] [--json] [-- <cmd...>]",
        "Verify stdlib-only reference oracle scripts are guard-protected and pass their verification command",
    ),
    (
        "quality query-amplification",
        "[--root <d>] [--trace <p>] [--max-delta <n>] [--max-ratio <f>] [--json] [-- <cmd...>]",
        "Verify Q(10N) SQL query count stays within constant bounds of Q(N) without N+1 amplification",
    ),
    (
        "quality eval-falsify",
        "[--root <d>] [--suite <p>] [--noop-cmd <cmd>] [--oracle-cmd <cmd>] [--bench-cmd <cmd>] [--bench-small-cmd <cmd>] [--bench-large-cmd <cmd>] [--bench-n <n>] [--bench-runs <n>] [--min-scale <f>] [--max-scale <f>] [--parity-runs <n>] [--skip-parity] [--json]",
        "Verify eval noop == 0.0, oracle == 1.0, output SHA-256 parity, and benchmark liveness scaling T(10N)/T(N)",
    ),
    (
        "quality coverage-groups",
        "--report <path> [--write] [--check-unrecorded] [--only <g>] [--ignore <g>] [--root <d>] [--json]",
        "Check coverage per group against recorded floors",
    ),
    (
        "quality mutation-plan",
        "[--shard <k/n>] [--base <r>] [--hunk-scoped] [--include-paired-tests] [--min-per-shard <n>] [--escalation] [--input <p>] [--glob <g>] [--exclude <g>] [--weights <p>] [--weight <t=c>] [--balance] [--format <lines|csv|diff|json>] [--root <d>] [--json] [items...]",
        "Plan mutation testing shards",
    ),
    (
        "quality mutation-survivors",
        "[--register <p>] [--tool <n>] [--mutants <p>] [--only <t...>] [--changed] [--ranges] [--include-paired-tests] [--base <r>] [--black-box-prefix <p>] [--min-black-box-kill-rate <f>] [--root <d>] [--json]",
        "Compare mutation survivors against the survivor register",
    ),
    (
        "quality changed-tests",
        "[suites...|all] [--base <r>] [--include-tier1] [--list] [--check-coverage] [--max-unmapped <n>] [--root <d>] [--json]",
        "Run or list the tests a change touches across binding Suites",
    ),
    (
        "quality test-counts",
        "[--head <n>] [--base-count <n>] [--report <p>] [--base <r>] [--write] [--root <d>] [--json]",
        "Check that the test count never falls",
    ),
    (
        "quality test-stability",
        "[--runs <n>] [--seed <n>...] [--changed] [--base <r>] [--root <d>] -- <command...>",
        "Rerun tests to detect flakiness",
    ),
    (
        "quality junit-slice",
        "--report <p> [--match <pat>] [--allow-skipped|--no-skipped] [--check-skipped] [--allow-skipped-prefix <p>] [--allow-skipped-reason <r>] [--json]",
        "Check a slice of a JUnit report",
    ),
    (
        "quality high-assurance",
        "<check-error-envelope|check-wire-compat|check-ssrf|check-ssrf-target|check-bundle-budget> [args...]",
        "Run high-assurance checks",
    ),
    (
        "quality high-assurance check-error-envelope",
        "--sample <p>... [--json]",
        "Check error responses against the error envelope",
    ),
    (
        "quality high-assurance check-wire-compat",
        "[--root <d>] [--lifecycle <draft|active|deployed>] --base-schema <p> --head-schema <p> [--base-version <v>] [--head-version <v>] [--reader-cmd <cmd>] [--payload <p>...] [--json]",
        "Check wire compatibility between schema versions",
    ),
    (
        "quality high-assurance check-ssrf",
        "[--target <url>...] [--targets-file <p>] [--allow-schemes <csv>] [--json]",
        "Check outbound targets against SSRF rules",
    ),
    (
        "quality high-assurance check-ssrf-target",
        "[--target <url>...] [--targets-file <p>] [--allow-schemes <csv>] [--json]",
        "Check outbound targets against SSRF rules",
    ),
    (
        "quality high-assurance check-bundle-budget",
        "[--budget <glob=bytes>...] [--config <p>] [--total-max <bytes>] [--root <d>] [--json]",
        "Check built bundle sizes against budgets",
    ),
    (
        "quality anti-tautology",
        "<check|oracle-independence|verify-oracle> [args...] | <paths...> [args...]",
        "Detect tautological tests and dependent oracles (bare paths run check)",
    ),
    (
        "quality anti-tautology check",
        "<paths...> [--base <r>] [--allow-skip-reason <r>...] [--root <d>] [--json]",
        "Detect tautological assertions in the given test files",
    ),
    (
        "quality anti-tautology oracle-independence",
        "--oracle <p> --impl <p> [--max-similarity <f>] [--shingle-size <n>] [--json]",
        "Check that a test oracle is independent of the implementation",
    ),
    (
        "quality anti-tautology verify-oracle",
        "--oracle <p> [--root <d>] [--json] --cmd <command...>",
        "Verify an oracle by running a command against it",
    ),
    (
        "quality test-tamper",
        "[--base <r>] [--head <r>] [--fail] [--root <d>] [--json]",
        "Detect weakened or deleted tests",
    ),
    (
        "quality holdout",
        "<lock|verify|status|unlock|context> [--slug <s>] [--paths <p>...] [--prove-red-cmd <cmd...>] [--expect <e>] [--verdict <v>] [--dispute <d>] [--ticket <t>] [--glossary <p>] [--adr-dir <d>] [--interfaces <p>...] [--root <d>] [--json]",
        "Manage holdout tests hidden from the implementer",
    ),
    (
        "quality universe",
        "[--root <d>] [--json]",
        "Report the quality universe of the repository",
    ),
    (
        "quality adr-tripwires",
        "[--run-commands] [--check-loop-breaker] [--gate <n>] [--root <d>] [--json]",
        "Check ADR tripwires",
    ),
    (
        "quality load-smoke",
        "[--url <spec>...] [--ready <url>] [--health-only] [--until-stopped] [--concurrency <n>] [--requests <n>] [--seconds <f>] [--min-requests <n>] [--timeout <f>] [--json]",
        "Send concurrent requests to a booted deliverable and require zero errors",
    ),
    (
        "quality parser-fuzz",
        "[--mode <parser|lister>] [--timeout <f>] [--extension <ext>] [--list-corpus] [--json] -- <command...>",
        "Fuzz a parser or lister command with a hostile corpus",
    ),
    (
        "merge",
        "[<branch> | --records | --deep] [--root <d>]",
        "Merge a local branch, land records, or run the deep tip proof",
    ),
    (
        "drain",
        "<plan|open|update|check|land|close|quarantine|split|clean|report|restore> [ref] [--root <d>] [--concurrency <n>] [--outcome <merged|waits|parked>] [--reason <r>...] [--result <p>] [--plan <p>] [--drain <token>] [--offline] [--all] [--final] [--take-over]",
        "Drain queued tickets across parallel worktrees",
    ),
    (
        "feature-preflight",
        "<ref> [--root <d>] [--base <b>] [--branch <b>]",
        "Verify ticket, branch, and working-tree readiness",
    ),
    (
        "lane",
        "[<base>] | --touches <base> <paths...>",
        "Classify changed files into the pages or full lane",
    ),
    (
        "split",
        "<check|apply> <ref> --plan <file> [--root <d>] [--offline]",
        "Validate or apply a ticket split plan",
    ),
    (
        "route",
        "[--root <d>] [--repo <d>...] [--decline <stage>] [--summary] [--fleet] [--fast] [--offline] [--json]",
        "Recommend the next method step or a fleet summary",
    ),
    (
        "companions",
        "[--check] [--require-installed] [--preamble] [--roles] [--config] [--discover] [--home <d>] [--root <d>] [--plugin-dir <name=path>...] [--json]",
        "Inspect companion plugins",
    ),
    (
        "plugin-pin",
        "[--root <d>] [--plugin <d>]",
        "Verify the pinned Ratchet plugin version and tree",
    ),
    (
        "documents",
        "<expire|cited|stale|passed|prunable> [pages...] [--root <d>]",
        "Manage method documents",
    ),
    (
        "questions",
        "<record|report> [--root <d>] [--skill <s>] [--key <k>] [--kind <direction|irreversible|tooling>] [--recommended <yes|no>]",
        "Record or report standing-answer proposals",
    ),
    (
        "timed",
        "<secs> [--grace <s>] -- <cmd...>",
        "Run a command with a wall-clock process-group timeout",
    ),
    (
        "expect-outputs",
        "[--root <d>] [--base <r>] [--json]",
        "List added or altered recorded outputs",
    ),
    (
        "fault-proxy",
        "--upstream <h:p> [--listen <h:p>] [--control <h:p>] -- <cmd...>",
        "Run a TCP fault-injection proxy with an HTTP control API",
    ),
    (
        "quotes",
        "<findings.json> [--record <k=p>...] [--root <d>]",
        "Verify review finding quotes against records",
    ),
    (
        "adr-renumber",
        "<from> <to> [--file <p>] [--base <r>] [--root <d>]",
        "Renumber an ADR and update its citations",
    ),
    (
        "drift",
        "[--root <d>] [--window <n>] [--json]",
        "Measure structural drift (co-change, hotspots, crowding)",
    ),
    (
        "release",
        "<bump|check|publish-check> [args...]",
        "Manage release tags, verification, and publish checks",
    ),
    (
        "release bump",
        "[--repo <d>] [--existing] [--notes <version>]",
        "Bump the release version, or print a version's release notes",
    ),
    (
        "release check",
        "<tag> [--repo <d>] [--remote <r>] [--main <ref>] [--local]",
        "Verify a release tag",
    ),
    (
        "release publish-check",
        "<start.json> [--root <d>] [--before-resume]",
        "Check that a pipeline run published only what it may",
    ),
    (
        "publish-check",
        "<start.json> [--root <d>] [--before-resume]",
        "Check that a pipeline run published only what it may",
    ),
    (
        "telemetry-sink",
        "--service <name> [--require <csv>] [--wait <secs>] [--port <p>] [--telemetry-dir <d>] -- <cmd...>",
        "Run a command with a local OTLP HTTP sink and verify required signals arrive for the service",
    ),
    (
        "application-types",
        "[<type>...]",
        "List application types or print which narrowed method questions apply",
    ),
    (
        "run-time",
        "<start|end|line> [--root <d>] [--branch <b>]",
        "Stamp or report pipeline run time and check counts",
    ),
    (
        "run-time start",
        "[--root <d>] [--branch <b>]",
        "Stamp the start time of a pipeline run in .ratchet/run-time.json",
    ),
    (
        "run-time end",
        "[--root <d>]",
        "Stamp the end time of a pipeline run in .ratchet/run-time.json",
    ),
    (
        "run-time line",
        "[--root <d>]",
        "Print the formatted run-time and check-count summary line",
    ),
    (
        "criteria-digest",
        "<heading> [<file>]",
        "Compute the git blob digest of a markdown criteria section from a file or stdin",
    ),
    (
        "stats",
        "[--repo <r>] [--dir <d>] [--since-days <n>] [--record-json <j>] [--json]",
        "Show or record telemetry stats",
    ),
    (
        "fleet",
        "[--root <d>...] [--host <h>...] [--versions-dir <d>] [--config <p>] [--json]",
        "Scan local and configured remote repositories",
    ),
    (
        "daemon",
        "<start|stop|status|workspace|invalidate|install-service|pool-check> [args...]",
        "Manage the local ratchetd gate daemon",
    ),
    (
        "daemon start",
        "[--repo <d>] [--socket <p>] [--poll-ms <ms>] [--no-watch] [--foreground]",
        "Start the gate daemon",
    ),
    ("daemon stop", "[--socket <p>]", "Stop the gate daemon"),
    (
        "daemon status",
        "[--socket <p>] [--json]",
        "Show the gate daemon status",
    ),
    (
        "daemon workspace",
        "[--repo <d>] [--socket <p>] [--changed <paths>] [--json]",
        "Show the daemon's workspace graph and affected crates",
    ),
    (
        "daemon invalidate",
        "[--socket <p>] [--paths <paths>] [--all]",
        "Invalidate cached gate results",
    ),
    (
        "daemon install-service",
        "[--unit-dir <d>] [--bin <p>] [--repo <d>] [--print-only] [--no-systemctl]",
        "Install the systemd user unit for ratchetd",
    ),
    (
        "daemon pool-check",
        "--program <bin> [--arg <a>...] [--max-warm <n>] [--json]",
        "Verify warm service pool acquire, reuse, and clean child reaping",
    ),
    (
        "cache",
        "<prune> [args...]",
        "Manage the unified external verdict cache",
    ),
    (
        "cache prune",
        "[--max-gb <n>] [--max-bytes <n>] [--cache-dir <d>] [--dry-run] [--json]",
        "Prune cached verdicts and scratch artifacts oldest-first to 85% of the size limit",
    ),
    (
        "tui",
        "[--once] [--json] [--no-ansi] [--interval-ms <ms>] [--max-frames <n>] [--repo <d>] [--socket <p>]",
        "Render the live gate, ceiling, cache, owed, and guard TUI",
    ),
    ("version", "[--json]", "Print the CLI version and target"),
    (
        "self-check",
        "[--root <d>]",
        "Verify the built-in guard protocol and docs budget",
    ),
];

fn find(path: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|(name, _, _)| *name == path)
}

fn children(path: &str) -> impl Iterator<Item = (&'static str, &'static Entry)> {
    let prefix = format!("{path} ");
    ENTRIES
        .iter()
        .filter_map(move |e| Some((e.0.strip_prefix(&prefix)?, e)))
        .filter(|(name, _)| !name.contains(' '))
}

#[must_use]
pub fn render(path: &str) -> Option<String> {
    let (_, synopsis, summary) = find(path)?;
    let mut text = format!("Usage: ratchet {path} {synopsis}")
        .trim_end()
        .to_owned();
    let _ = write!(text, "\n\n{summary}");
    let mut subs = children(path).peekable();
    if subs.peek().is_some() {
        text.push_str("\n\nSubcommands:");
        for (name, (_, synopsis, summary)) in subs {
            let _ = write!(text, "\n  {name} {synopsis}\n      {summary}");
        }
    }
    text.push_str("\n\nOptions:\n  -h, --help  Show this help message");
    Some(text)
}

#[must_use]
pub fn usage(path: &str) -> String {
    render(path).unwrap_or_default()
}

#[must_use]
pub fn requested(args: &[&str]) -> Option<String> {
    if args.first() == Some(&"gate") {
        return None;
    }
    if !args
        .iter()
        .take_while(|a| **a != "--")
        .any(|a| matches!(*a, "-h" | "--help"))
    {
        return None;
    }
    let words: Vec<&str> = args
        .iter()
        .take_while(|a| !a.starts_with('-'))
        .copied()
        .collect();
    let path = (1..=words.len())
        .rev()
        .map(|n| (n, words[..n].join(" ")))
        .find(|(_, path)| find(path).is_some());
    match path {
        Some((n, path)) if n == words.len() || children(&path).next().is_none() => render(&path),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::io;

    use ratchet_core::ExitCode;
    use ratchet_core::runner::SystemExecutor;

    use super::{ENTRIES, render, usage};

    fn invoke(args: &[&str]) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut stdin = io::empty();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = crate::run_in_dir(
            &owned,
            &std::env::temp_dir(),
            &SystemExecutor,
            &mut stdin,
            &mut out,
            &mut err,
        );
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    #[test]
    fn every_entry_answers_both_help_flags_with_its_usage() {
        for (path, _, _) in ENTRIES {
            let expected = format!("{}\n", usage(path));
            assert!(expected.starts_with(&format!("Usage: ratchet {path}")));
            for flag in ["--help", "-h"] {
                let mut args: Vec<&str> = path.split(' ').collect();
                args.push(flag);
                let (code, out, err) = invoke(&args);
                assert_eq!((code, err.as_str()), (ExitCode::Ok, ""), "{args:?}");
                assert_eq!(out, expected, "{args:?}");
            }
        }
    }

    #[test]
    fn entries_are_unique_and_cover_every_listed_command() {
        let paths: BTreeSet<&str> = ENTRIES.iter().map(|(path, _, _)| *path).collect();
        assert_eq!(paths.len(), ENTRIES.len());
        let listed: Vec<&str> = crate::HELP_TEXT
            .split("Commands:\n")
            .nth(1)
            .unwrap_or_default()
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| !matches!(*name, "gate" | "help"))
            .collect();
        assert!(listed.len() > 40);
        for name in listed {
            assert!(paths.contains(name), "no help entry for '{name}'");
        }
    }

    #[test]
    fn groups_list_their_subcommands_and_leaves_do_not() {
        let ci = usage("ci");
        assert!(ci.starts_with("Usage: ratchet ci <subcommand> [args...]\n\nRun CI"));
        assert!(ci.contains("\n\nSubcommands:\n  jobs [--deep]"));
        assert!(ci.contains("\n  with-service --boot <cmd> --ready <url>"));
        assert!(!ci.contains("\n  forge-runs tier1"));
        assert!(ci.ends_with("\n\nOptions:\n  -h, --help  Show this help message"));
        assert!(!usage("ci jobs").contains("Subcommands:"));
        assert_eq!(
            usage("next"),
            "Usage: ratchet next\n\nRecommend the single next repository action\n\nOptions:\n  -h, --help  Show this help message"
        );
        assert_eq!(render("no-such"), None);
        assert_eq!(usage("no-such"), "");
    }

    #[test]
    fn positionals_fall_back_to_the_command_and_unknown_commands_stay_errors() {
        let (code, out, _) = invoke(&["drain", "split", "T-1", "--plan", "p.json", "--help"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, format!("{}\n", usage("drain")));
        let (code, out, _) = invoke(&["timed", "5", "-h"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, format!("{}\n", usage("timed")));
        let (code, out, _) = invoke(&["quality", "holdout", "lock", "--help"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, format!("{}\n", usage("quality holdout")));
        let (code, out, err) = invoke(&["ci", "no-such-sub", "--help"]);
        assert_eq!(code, ExitCode::Usage);
        assert_eq!(out, "");
        assert!(err.contains("unknown subcommand 'no-such-sub'"));
        let (code, out, err) = invoke(&["no-such-command", "--help"]);
        assert_eq!(code, ExitCode::Usage);
        assert_eq!(out, "");
        assert!(err.contains("unknown command 'no-such-command --help'"));
        let (code, out, err) = invoke(&["daemon", "--help"]);
        assert_eq!((code, err.as_str()), (ExitCode::Ok, ""));
        assert!(out.contains("install-service"));
        let (code, out, err) = invoke(&["daemon", "install-service", "--help"]);
        assert_eq!((code, err.as_str()), (ExitCode::Ok, ""));
        assert!(out.starts_with("Usage: ratchet daemon install-service "));
    }

    #[test]
    fn help_after_the_separator_belongs_to_the_wrapped_command() {
        let (code, out, err) = invoke(&["timed", "5", "--", "true", "--help"]);
        assert_eq!((code, out.as_str(), err.as_str()), (ExitCode::Ok, "", ""));
    }

    #[test]
    fn gate_keeps_its_own_per_gate_help() {
        let (code, out, _) = invoke(&["gate", "commits", "--help"]);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.starts_with("Usage: ratchet gate commits"));
    }
}
