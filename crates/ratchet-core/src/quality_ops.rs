#[path = "quality_ops/amplification_eval.rs"]
pub mod amplification_eval;
#[path = "quality_ops/antitautology_ext.rs"]
pub mod antitautology_ext;
#[path = "quality_ops/boundary_checks.rs"]
pub mod boundary_checks;
#[path = "quality_ops/cov_rust.rs"]
pub mod cov_rust;
#[path = "quality_ops/diff_cov.rs"]
pub mod diff_cov;
mod git_util;
#[path = "quality_ops/hazards.rs"]
pub mod hazards;
#[path = "quality_ops/lexer.rs"]
pub mod lexer;
#[path = "quality_ops/metrics.rs"]
pub mod metrics;
mod misc_util;
#[path = "quality_ops/mutants_ext.rs"]
pub mod mutants_ext;
mod probes;
mod proc_util;
#[path = "quality_ops/rustdoc_checks.rs"]
pub mod rustdoc_checks;
#[path = "quality_ops/semantic_mutants.rs"]
pub mod semantic_mutants;
mod tautology;
mod xml;

#[allow(clippy::wildcard_imports)]
pub use changed_tests::*;
#[allow(clippy::wildcard_imports)]
pub use coverage::*;
#[allow(clippy::wildcard_imports)]
use git_util::*;
#[allow(clippy::wildcard_imports)]
use misc_util::*;
#[allow(clippy::wildcard_imports)]
pub use mutation::*;
#[allow(clippy::wildcard_imports)]
pub use probes::*;
#[allow(clippy::wildcard_imports)]
use proc_util::*;
#[allow(clippy::wildcard_imports)]
pub use security_checks::*;
#[allow(clippy::wildcard_imports)]
pub use tautology::*;
#[allow(clippy::wildcard_imports)]
pub use xml::*;

mod changed_tests;
mod coverage;
mod mutation;
mod security_checks;

pub use antitautology_ext::{
    KIND_DISCARDED_VERDICT, KIND_SILENT_CATCH, KIND_SLEEP_IN_TEST, KIND_VACUOUS_CONDITION,
    KIND_WEAK_ASSERTION,
};
pub use diff_cov::{
    DiffCoverageOptions, DiffCoverageReport, evaluate_diff_coverage, parse_llvm_cov_json,
};
pub use lexer::{
    SourceLang, TokKind, Token, is_product_exempt_test_path, lex_source,
    load_configured_test_globs, rust_has_cfg_test, strip_comments_preserving_lines,
    strip_rust_cfg_test_tokens,
};
pub use metrics::{
    CloneFinding, DiffClonesOptions, DiffClonesReport, FileMetrics, FunctionMetrics,
    HalsteadMetrics, HotspotEntry, HotspotOptions, HotspotReport, MetricSummaryStats,
    MetricViolation, MetricsCeilings, MetricsCeilingsOverride, MetricsOptions, MetricsReport,
    analyze_source_metrics, evaluate_code_metrics, evaluate_diff_clones,
    evaluate_hotspot_complexity, load_metrics_ceilings,
};
pub use mutants_ext::{
    MutateHunksOptions, MutateHunksReport, clamp_effective_shards, compute_escalation_stages,
    discover_paired_product_targets, parse_cargo_mutants_outcomes_json, plan_or_run_mutate_hunks,
};

pub const THRESHOLDS_REL: &str = "quality/thresholds.toml";
pub const MUTATION_REGISTER_REL: &str = "quality/mutation-register.toml";
pub const BINDING_REL: &str = "docs/process/binding.md";
pub const FLAGS_REL: &str = "docs/process/flags.md";
pub const HOLDOUT_LOCK_REL: &str = ".ratchet/holdout-lock.json";
pub const TIMING_LOG_REL: &str = ".ratchet/timing.jsonl";
pub const TELEMETRY_LOG_REL: &str = ".ratchet/telemetry.jsonl";
pub const PROBE_FIELD: &str = "__ratchet_forward_compat_probe__";
pub const PROBE_VALUE: &str = "additive-v-next";
pub const DEFAULT_MAX_SIMILARITY: f64 = 0.75;
pub const DEFAULT_SHINGLE_SIZE: usize = 5;
pub const KIND_ZERO_ASSERTION: &str = "zero-assertion";
pub const KIND_SELF_COMPARISON: &str = "self-comparison";
pub const KIND_EARLY_RETURN_SKIP: &str = "early-return-skip";
pub const KIND_MOCK_ONLY: &str = "mock-only";
pub const KIND_GROUND_TRUTH_MUTATED: &str = "ground-truth-mutated";
pub const DEFAULT_BLACK_BOX_PREFIXES: &[&str] = &[
    "tests/acceptance/",
    "tests/contracts/",
    "tests/spec/",
    "tests/ground-truth/",
];

const EXCLUDED_FROM_COVERAGE_SCAN: &[&str] = &[".xml", ".toml", ".md", ".json", ".lock", ".d.ts"];
const TS_JS_SUFFIXES: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
const BRACE_SUFFIXES: &[&str] = &[
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".rs", ".go", ".kt", ".cs", ".cpp", ".cc", ".c",
    ".swift", ".zig",
];
const SOURCE_SUFFIXES: &[&str] = &[
    ".py", ".pyi", ".rs", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".go",
    ".c", ".cc", ".cpp", ".cxx", ".h", ".hpp", ".cs", ".kt", ".kts", ".swift", ".scala", ".ex",
    ".exs", ".zig", ".php", ".lua",
];
const DEFAULT_TEST_PATTERNS: &[&str] = &[
    "tests/**",
    "test/**",
    "**/tests/**",
    "**/__tests__/**",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/test_*.*",
];
const NON_PRODUCT_PATTERNS: &[&str] = &[
    ".github/**",
    ".claude/**",
    ".gemini/**",
    ".codex/**",
    ".grok/**",
    ".opencode/**",
    ".pi/**",
    ".agents/**",
    ".scratch/**",
    ".ratchet/**",
    "guards/**",
    "quality/**",
    "docs/**",
    "formal/**",
    "evals/**",
];
const INTERFACE_SUFFIXES: &[&str] = &[
    ".pyi", ".d.ts", ".h", ".hpp", ".proto", ".graphql", ".wit", ".idl", ".sql", ".yaml", ".yml",
    ".json", ".md",
];
const BLOCKED_HOST_EXACT: &[&str] = &["localhost", "metadata.google.internal", "metadata"];
const BLOCKED_HOST_SUFFIXES: &[&str] = &[".localhost", ".local", ".internal"];
const INTERNAL_PATH_ROOTS: &[&str] = &[
    "/home/",
    "/Users/",
    "/srv/",
    "/var/",
    "/opt/",
    "/app/",
    "/workspace/",
    "/etc/",
    "/root/",
];
const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const MUTANT_STATES: &[&str] = &[
    "killed",
    "survived",
    "uncovered",
    "timeout",
    "undecided",
    "unviable",
    "skipped",
];
const BROAD_EXCLUSION_PATTERNS: &[&str] = &["*", "**", "**/*", "."];
const INACTIVE_ADR_STATUSES: &[&str] = &["superseded", "deprecated", "rejected", "retired"];
const WHOLE_FILE_LINES: usize = 1_000_000;

#[cfg(test)]
mod tests {
    use crate::json::JsonValue;
    use crate::toml::parse_toml;
    use crate::workspace::WorkspaceGraph;
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-ops-{prefix}-{}-{stamp}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_rel(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        let _ = path.parent().map(fs::create_dir_all);
        let _ = fs::write(path, content);
    }

    fn git_run(root: &Path, args: &[&str]) {
        let res = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@e.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@e.com")
            .output();
        assert!(res.is_ok_and(|o| o.status.success()));
    }

    fn init_git(root: &Path) {
        git_run(root, &["init", "-b", "main"]);
        git_run(root, &["config", "user.name", "T"]);
        git_run(root, &["config", "user.email", "t@e.com"]);
    }

    #[test]
    fn xml_and_helper_utilities_cover_edge_cases() {
        let xml = "<?xml version=\"1.0\"?><!DOCTYPE root><!-- c --><root a='&amp;&lt;&gt;&quot;&apos;&#65;&#x42;&unknown;'><![CDATA[raw]]><empty/></root>";
        let evs = parse_xml_events(xml);
        assert!(evs.is_ok());
        for bad in [
            "<!-- unclosed",
            "<![CDATA[unclosed",
            "<?unclosed",
            "<unclosed",
            "<a b></a>",
            "<a b=unquoted></a>",
            "<a b='unclosed></a>",
            "</a>",
            "<a></b>",
            "<></>",
            "<a>",
            "   ",
        ] {
            assert!(parse_xml_events(bad).is_err(), "expected err on {bad}");
        }

        assert_eq!(
            shlex_split("a 'b c' \"d \\\"e\" f\\ g"),
            vec!["a", "b c", "d \"e", "f g"]
        );
        assert!(is_valid_iso_date("2024-02-29"));
        assert!(!is_valid_iso_date("2023-02-29"));
        assert!(!is_valid_iso_date("2024-04-31"));
        assert!(!is_valid_iso_date("2024-13-01"));
        assert!(!is_valid_iso_date("bad"));
        assert!(!is_valid_iso_date("abcd-ef-gh"));
        assert_eq!(unix_secs_to_ymd_hms(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(
            unix_secs_to_ymd_hms(86_400 * 365 * 50),
            (2019, 12, 20, 0, 0, 0)
        );
        assert_eq!(
            lexical_normalize(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        assert!(normalize_rel_within_root("", Path::new(".")).is_none());
        assert!(normalize_rel_within_root(".", Path::new(".")).is_none());
        assert!(normalize_rel_within_root("/etc/passwd", Path::new("/tmp")).is_none());
        assert_eq!(
            extract_backticked("`a` and `b` and `unclosed"),
            vec!["a", "b"]
        );
        assert!(has_executable_code("a.rs", "fn main() {}"));
        assert!(!has_executable_code("a.rs", "struct S;"));
        assert!(has_executable_code("a.py", "x = 1\n"));
        assert!(!has_executable_code(
            "a.py",
            "# c\nimport os\nfrom x import y\npass\n"
        ));
        assert!(has_executable_code(
            "a.go",
            "package p\n/* c */\nfunc f() {}\n"
        ));
        assert!(!has_executable_code("a.go", "package p // c\n"));
        assert!(has_executable_code("a.ts", "const x = \"a\\\"b\";\n"));
        assert!(!has_executable_code(
            "a.ts",
            "export interface X {}\nexport type Y = string;\n"
        ));
        assert!(has_executable_code("a.rb", "puts 1"));
        assert!(
            run_process_with_timeout(&[], Path::new("."), None, Duration::from_secs(1), &[])
                .is_err()
        );
        let tout = run_process_with_timeout(
            &[
                String::from("sh"),
                String::from("-c"),
                String::from("sleep 1"),
            ],
            Path::new("."),
            None,
            Duration::from_millis(30),
            &[],
        );
        assert!(tout.is_ok_and(|o| o.timed_out));
        let root = temp_dir("helpers");
        write_rel(&root, "a/b.txt", "x");
        write_rel(&root, ".git/ignored", "x");
        assert_ne!(git_seen_files(&root), Vec::<String>::new());
        assert_eq!(mutation_unit_bounds(&[], 1), (0, 0));
        assert_eq!(hash_unit_lines(&[], 0, 0), "unknown");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn coverage_groups_full_branch_matrix() {
        let root = temp_dir("cov-all");
        let bad_combo = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![],
                write_back: true,
                check_unrecorded: false,
                only: vec![String::from("src/**")],
                ignore: vec![],
            },
        );
        assert!(!bad_combo.ok);
        assert_ne!(bad_combo.format_text(), "");
        assert!(bad_combo.to_json().contains("\"ok\":false"));

        let missing_rep = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!missing_rep.ok);

        write_rel(&root, "coverage.xml", "<coverage/>");
        let no_thresh = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("coverage.xml")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!no_thresh.ok);

        write_rel(&root, THRESHOLDS_REL, "bad = [");
        let bad_toml = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("coverage.xml")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!bad_toml.ok);

        write_rel(&root, THRESHOLDS_REL, "[ceilings]\nseconds = 10\n");
        let empty_groups = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("coverage.xml")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!empty_groups.ok);

        write_rel(&root, "src/core.rs", "pub fn a() -> i32 { 1 }\n");
        write_rel(&root, "src/unrec.rs", "pub fn u() -> i32 { 2 }\n");
        write_rel(&root, "src/app.rs", "pub fn b() -> i32 { 3 }\n");
        write_rel(&root, "src/orphan.rs", "pub fn o() -> i32 { 4 }\n");
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[ceilings]\nx = 1\n[rust.coverage.core]\npaths = [\"src/core.rs\", \"src/unrec.rs\"]\nabsolute = true\n\n[rust.coverage.stale]\npaths = [\"src/missing.rs\"]\nabsolute = true\n\n[rust.coverage.app]\npaths = [\"src/app.rs\"]\n\n[rust.coverage.unused]\npaths = [\"src/unused.rs\"]\n",
        );

        write_rel(&root, "bad.lcov", "TN:test\n");
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![PathBuf::from("bad.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![],
                    ignore: vec![],
                },
            )
            .ok
        );
        write_rel(
            &root,
            "bad_da.lcov",
            "SF:src/core.rs\nDA:1,notanint\nend_of_record\n",
        );
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![PathBuf::from("bad_da.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![],
                    ignore: vec![],
                },
            )
            .ok
        );

        let abs_core = root.join("src/core.rs");
        let lcov = format!(
            "SF:{}\nDA:1,1\nBRDA:1,0,0,1\nBRDA:1,0,1,0\nend_of_record\nSF:src/app.rs\nDA:1,1\nDA:2,0\nend_of_record\nSF:src/orphan.rs\nDA:1,1\nend_of_record\n",
            abs_core.display()
        );
        write_rel(&root, "cov.lcov", &lcov);
        let rep_fail = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![root.join("cov.lcov")],
                write_back: false,
                check_unrecorded: true,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!rep_fail.ok);
        let txt = rep_fail.format_text();
        assert!(txt.contains("needs 100%"));
        assert!(txt.contains("no line threshold recorded"));
        assert!(txt.contains("measured but in no coverage group"));
        assert!(txt.contains("stale absolute path"));
        assert!(txt.contains("no recorded executable lines"));

        let only_none = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("cov.lcov")],
                write_back: false,
                check_unrecorded: false,
                only: vec![String::from("nope/**")],
                ignore: vec![],
            },
        );
        assert!(!only_none.ok);

        write_rel(
            &root,
            "cobertura.xml",
            "<coverage><sources><source>src</source></sources><packages><package><classes><class filename=\"core.rs\"><lines><line number=\"1\" hits=\"1\" condition-coverage=\"100% (2/2)\"/></lines></class><class filename=\"app.rs\"><lines><line hits=\"1\"/></lines></class></classes></package></packages></coverage>",
        );
        let write_ok = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("cobertura.xml")],
                write_back: true,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(write_ok.ok, "{:?}", write_ok.problems);
        assert!(write_ok.format_text().contains("coverage: green"));

        write_rel(
            &root,
            "app_low.lcov",
            "SF:src/app.rs\nDA:1,0\nend_of_record\n",
        );
        let low = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![PathBuf::from("app_low.lcov")],
                write_back: true,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!low.ok);
        assert!(low.problems.iter().any(|p| p.contains("below the ratchet")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mutation_plan_and_survivors_full_matrix() {
        let root = temp_dir("mut-all");
        init_git(&root);
        assert_eq!(parse_shard_spec("1/2"), Ok((1, 2)));
        assert!(parse_shard_spec("bad").is_err());
        assert!(parse_shard_spec("0/2").is_err());
        assert!(parse_shard_spec("3/2").is_err());
        assert_eq!(
            parse_weight_spec("a.rs=2.5"),
            Ok((String::from("a.rs"), 2.5))
        );
        assert!(parse_weight_spec("noequals").is_err());
        assert!(parse_weight_spec("=1").is_err());
        assert!(parse_weight_spec("a.rs=-1").is_err());

        write_rel(&root, "empty.json", "   ");
        assert_eq!(
            load_mutation_weights(&root.join("empty.json")),
            Ok(BTreeMap::new())
        );
        write_rel(&root, "dict.json", r#"{"a.rs": 4.0}"#);
        assert_eq!(
            load_mutation_weights(&root.join("dict.json")).map(|m| m.len()),
            Ok(1)
        );
        write_rel(
            &root,
            "rows.jsonl",
            "{\"path\":\"a.rs\",\"seconds\":2}\n{\"path\":\"a.rs\",\"seconds\":6}\n{\"item\":\"b.rs\",\"cost\":3}\n",
        );
        let w = load_mutation_weights(&root.join("rows.jsonl")).unwrap_or_default();
        assert_eq!(w.get("a.rs"), Some(&4.0));
        assert_eq!(w.get("b.rs"), Some(&3.0));

        write_rel(&root, "src/a.rs", "fn a() {\n  1\n}\n");
        let plan_lines = run_mutation_plan(
            &root,
            &MutationPlanOptions {
                items: vec![
                    String::from("src/a.rs"),
                    String::from("src/b.rs:1-3"),
                    String::from("src/b.rs:4-6"),
                    String::from("src/b.rs:10-12"),
                    String::from("skip.rs"),
                    String::new(),
                ],
                includes: vec![String::from("src/**")],
                excludes: vec![String::from("skip.rs")],
                shard_index: 1,
                shard_total: 2,
                weights: BTreeMap::from([(String::from("src/a.rs"), 10.0)]),
                balance: true,
                format: MutationPlanFormat::Lines,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_lines.contains("src/a.rs"));
        assert_eq!(
            run_mutation_plan(
                &root,
                &MutationPlanOptions {
                    items: vec![],
                    includes: vec![],
                    excludes: vec![],
                    shard_index: 1,
                    shard_total: 1,
                    weights: BTreeMap::new(),
                    balance: false,
                    format: MutationPlanFormat::Csv,
                    ..MutationPlanOptions::default()
                }
            ),
            ""
        );
        let diff_out = run_mutation_plan(
            &root,
            &MutationPlanOptions {
                items: vec![String::from("src/a.rs"), String::from("src/b.rs:2-3")],
                includes: vec![],
                excludes: vec![],
                shard_index: 1,
                shard_total: 1,
                weights: BTreeMap::new(),
                balance: false,
                format: MutationPlanFormat::Diff,
                ..MutationPlanOptions::default()
            },
        );
        assert!(diff_out.contains("+++ b/src/a.rs"));
        assert!(diff_out.contains("@@ -2,0 +2,2 @@"));

        let (_, p_bad_toml) = parse_mutation_register("bad = [");
        assert_ne!(p_bad_toml, Vec::<String>::new());
        let (_, p_extra) = parse_mutation_register("extra = 1\nsurvivor = \"nope\"\n");
        assert_eq!(p_extra.len(), 2);
        let (_, p_nottbl) = parse_mutation_register("survivor = [1]\n");
        assert_ne!(p_nottbl, Vec::<String>::new());

        write_rel(
            &root,
            "src/calc.rs",
            "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        );
        git_run(&root, &["add", "."]);
        git_run(&root, &["commit", "-m", "base"]);
        write_rel(
            &root,
            "src/calc.rs",
            "fn add(a: i32, b: i32) -> i32 {\n    a + b + 0\n}\n",
        );
        assert_ne!(
            changed_mutation_scope(&root, Some("HEAD"), false),
            Vec::<String>::new()
        );
        assert_ne!(
            changed_mutation_scope(&root, Some("HEAD"), true),
            Vec::<String>::new()
        );

        let lines = ["fn add(a: i32, b: i32) -> i32 {", "    a + b + 0", "}"];
        let hash = hash_unit_lines(&lines, 0, 3);
        let reg = format!(
            "[[survivor]]\ntool = \"m\"\nidentity = \"src/calc.rs:Op:-@2:5-2:6\"\nfunction_hash = \"{hash}\"\nreason = \"equivalent mutant documented carefully\"\ndate = 2026-04-01\n\
             [[survivor]]\ntool = \"m\"\nidentity = \"src/calc.rs:Op:stale@2:5-2:6\"\nfunction_hash = \"{hash}\"\nreason = \"stale entry for testing stale detection\"\ndate = 2026-04-01\n\
             [[survivor]]\ntool = \"m\"\nidentity = \"src/calc.rs:Op:to@2:5-2:6\"\nfunction_hash = \"{hash}\"\nreason = \"timeout entry for testing timeout check\"\ndate = 2026-04-01\n"
        );
        write_rel(&root, MUTATION_REGISTER_REL, &reg);

        let mutants = "\
not-json
{\"file\":\"src/calc.rs\",\"mutator\":\"\",\"status\":\"bad\",\"start\":[0,1]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"status\":\"killed\",\"start\":[2,5],\"unit\":[9,10]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"*\",\"status\":\"killed\",\"start\":[2,5],\"end\":[2,6],\"unit\":[1,3],\"killed_by\":[\"tests/unit/a.rs\"]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"-\",\"status\":\"survived\",\"start\":[2,5],\"end\":[2,6]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"/\",\"status\":\"survived\",\"start\":[2,5],\"end\":[2,6]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"+\",\"status\":\"undecided\",\"start\":[2,5],\"end\":[2,6]}
{\"file\":\"src/calc.rs\",\"mutator\":\"Op\",\"replacement\":\"to\",\"status\":\"timeout\",\"start\":[2,5],\"end\":[2,6]}
";
        let rep = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("m")),
                mutants_path: None,
                mutants_stdin: Some(mutants.to_owned()),
                register_path: None,
                only: vec![String::from("src/calc.rs:1-3")],
                black_box_prefixes: vec![String::from("tests/acceptance/")],
                min_black_box_kill_rate: Some(0.5),
            },
        );
        assert!(!rep.ok);
        assert!(rep.format_text().contains("mutation: red:"));
        assert!(rep.to_json().contains("\"green\":false"));

        let missing_m = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("m")),
                mutants_path: Some(PathBuf::from("nope.jsonl")),
                mutants_stdin: None,
                register_path: None,
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!missing_m.ok);

        let empty_m = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: Some(String::from("m")),
                mutants_path: None,
                mutants_stdin: Some(String::new()),
                register_path: None,
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!empty_m.ok);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_tests_counts_stability_and_junit_slice_full_matrix() {
        let root = temp_dir("ct-tc-js");
        let no_git = run_changed_tests(&root, &ChangedTestsOptions::default());
        assert!(no_git.ok);
        assert!(no_git.to_json().contains("\"base\":null"));

        init_git(&root);
        write_rel(
            &root,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n| unit | `just test` | `tests/**` | `just t` |\n\n| Sources | Suite | Tests |\n| --- | --- | --- |\n| `src/**` | unit | `tests/test_extra.py` |\n",
        );
        write_rel(
            &root,
            FLAGS_REL,
            "| Flag | Owner |\n| --- | --- |\n| `old_flag` | team |\n",
        );
        write_rel(
            &root,
            "src/lib.rs",
            "pub fn f() {}\n#[cfg(test)]\nmod t {}\n",
        );
        write_rel(&root, "tests/lib_test.rs", "fn t() {}\n");
        write_rel(&root, "app/a.py", "x = 1\n");
        write_rel(&root, "tests/test_a.py", "def test_a(): assert 1 == 1\n");
        write_rel(
            &root,
            "tests/test_extra.py",
            "def test_e(): assert 1 == 1\n",
        );
        write_rel(&root, "web/b.ts", "export const b = 1;\n");
        write_rel(
            &root,
            "web/b.spec.ts",
            "test('b', () => expect(1).toBe(1));\n",
        );
        git_run(&root, &["add", "."]);
        git_run(&root, &["commit", "-m", "base"]);

        write_rel(
            &root,
            "src/lib.rs",
            "pub fn f() { let _ = 1; }\n#[cfg(test)]\nmod t {}\n",
        );
        write_rel(&root, "app/a.py", "x = 2\n");
        write_rel(&root, "web/b.ts", "export const b = 2;\n");
        write_rel(&root, "tests/test_a.py", "def test_a(): assert 2 == 2\n");
        let ct = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                list_only: true,
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct.ok);
        assert!(ct.format_text().contains("tests/test_extra.py"));
        assert!(ct.impacted_tests.contains(&String::from("web/b.spec.ts")));
        assert!(
            ct.impacted_tests
                .contains(&String::from("tests/lib_test.rs"))
        );

        // Actual test execution + named suites + deferred suite + none run_files + failing runner + unknown suite
        write_rel(
            &root,
            BINDING_REL,
            "\
## Gates
| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| unit | `pytest` | 1 | | `just test` |
| e2e | `pytest` | 2 | | `just e2e` |

## Tests
| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| main | `just test` | `tests/**` | `echo RAN` |
| e2e | `just e2e` | `e2e/**` | `echo E2E` |
| unrunnable | `just slow` | `slow/**` | none: full db only |
| fail_suite | `just fail` | `fail/**` | `sh -c 'echo boom >&2; exit 1' --` |
| bad_bin | `just bad` | `bad/**` | `/nonexistent-ratchet-test-runner` |
| empty_globs | `just empty` | no_globs | echo plain |
| plain_run | `just plain` | `plain/**` | echo plain |
",
        );
        write_rel(&root, "e2e/test_e2e.py", "def test_e(): pass\n");
        write_rel(&root, "slow/test_s.py", "def test_s(): pass\n");
        write_rel(&root, "fail/test_f.py", "def test_f(): pass\n");
        write_rel(&root, "bad/test_b.py", "def test_b(): pass\n");

        // Default scope selects deferred (tier 2) suite `e2e`
        let ct_def = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_def.ok);
        assert!(ct_def.format_text().contains("E2E"));

        // Named suite `main` executes `echo RAN`
        let ct_main = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("main")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_main.ok);
        assert!(ct_main.format_text().contains("RAN"));

        // `none:` Run files reports skipped cleanly
        let ct_unrun = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("unrunnable")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_unrun.ok);
        assert!(ct_unrun.format_text().contains("not run"));

        // Failing runner exits red with stderr
        let ct_fail = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("fail_suite")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!ct_fail.ok);
        assert!(ct_fail.format_text().contains("boom"));
        assert!(ct_fail.format_text().contains("changed_tests: red"));

        // Missing binary runner fails cleanly
        let ct_bad_bin = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("bad_bin")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!ct_bad_bin.ok);
        assert!(ct_bad_bin.format_text().contains("cannot run"));

        // Unknown suite name fails cleanly
        let ct_unk = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("nope")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!ct_unk.ok);
        assert!(ct_unk.format_text().contains("unknown suite"));

        // `all` and default non-deferred suite (tier 1 only)
        write_rel(
            &root,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n| empty_match | `just x` | `nomatch/**` | `echo x` |\n",
        );
        let ct_zero = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_zero.ok);
        assert!(ct_zero.format_text().contains("no impacted test files"));
        let ct_all_zero = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("all")],
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_all_zero.ok);

        write_rel(
            &root,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Files | Run files |\n| --- | --- | --- | --- |\n| a | `just a` | `tests/**` | `just a` |\n| b | `just b` | `tests/**` | `just b` |\n",
        );
        let clash = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(!clash.ok);

        write_rel(&root, "suite_only.xml", "<testsuite tests=\"5\"/>");
        assert_eq!(count_tests_in_report(&root.join("suite_only.xml")), Ok(5));
        write_rel(
            &root,
            "vitest_arr.json",
            r#"{"testResults":[{"assertionResults":[{"title":"a"},{"title":"b"}]}]}"#,
        );
        assert_eq!(count_tests_in_report(&root.join("vitest_arr.json")), Ok(2));
        write_rel(&root, "bad_rep.json", r#"{"other":1}"#);
        assert!(count_tests_in_report(&root.join("bad_rep.json")).is_err());

        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: None,
                    base_count: None,
                    reports: vec![],
                    base: None,
                    write_back: false,
                }
            )
            .exit_code,
            2
        );
        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: Some(-1),
                    base_count: Some(1),
                    reports: vec![],
                    base: None,
                    write_back: false,
                }
            )
            .exit_code,
            2
        );
        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: None,
                    base_count: None,
                    reports: vec![PathBuf::from("missing.xml")],
                    base: None,
                    write_back: false,
                }
            )
            .exit_code,
            1
        );
        write_rel(&root, THRESHOLDS_REL, "[tests]\ncount = 2\n");
        let raised = evaluate_test_counts(
            &root,
            &TestCountsOptions {
                head: Some(5),
                base_count: None,
                reports: vec![],
                base: None,
                write_back: true,
            },
        );
        assert_eq!(raised.exit_code, 0);
        assert!(raised.to_json().contains("\"ok\":true"));

        write_rel(&root, FLAGS_REL, "| Flag | Owner |\n| --- | --- |\n");
        let retired_flag = evaluate_test_counts(
            &root,
            &TestCountsOptions {
                head: Some(3),
                base_count: Some(5),
                reports: vec![],
                base: Some(String::from("HEAD")),
                write_back: false,
            },
        );
        assert_eq!(retired_flag.exit_code, 0);
        assert!(retired_flag.message.contains("retired flag"));

        let stab_auto = run_test_stability(
            &root,
            &TestStabilityOptions {
                runs: 2,
                seeds: vec![],
                changed: true,
                suites: vec![],
                base: Some(String::from("HEAD")),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo {seed} {files}"),
                ],
            },
        );
        assert_eq!(stab_auto.exit_code, 1);

        write_rel(&root, BINDING_REL, "# empty\n");
        let stab_ok = run_test_stability(
            &root,
            &TestStabilityOptions {
                runs: 1,
                seeds: vec![],
                changed: true,
                suites: vec![],
                base: Some(String::from("HEAD")),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo {seed}"),
                    String::from("{files}"),
                ],
            },
        );
        assert_eq!(stab_ok.exit_code, 0);

        let js_missing = evaluate_junit_slice(&JunitSliceOptions {
            report: root.join("nope.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        });
        assert!(!js_missing.ok);
        assert!(
            js_missing
                .format_text(
                    &root.join("nope.xml"),
                    &JunitSliceOptions {
                        report: root.join("nope.xml"),
                        matches: vec![],
                        allow_skipped: false,
                        check_skipped: false,
                        allow_skipped_prefixes: vec![],
                        allow_skipped_reasons: vec![],
                    }
                )
                .contains("missing report")
        );

        write_rel(&root, "bad.xml", "<broken");
        assert!(
            !evaluate_junit_slice(&JunitSliceOptions {
                report: root.join("bad.xml"),
                matches: vec![],
                allow_skipped: false,
                check_skipped: false,
                allow_skipped_prefixes: vec![],
                allow_skipped_reasons: vec![],
            })
            .ok
        );

        write_rel(
            &root,
            "full.xml",
            "<testsuite><testcase file=\"a.py\" name=\"t1\"/><testcase file=\"b.py\" name=\"t2\"><error/></testcase><testcase file=\"c.py\" name=\"t3\"><skipped>body reason</skipped></testcase><testcase file=\"d.py\" name=\"t4\"><skipped/></testcase></testsuite>",
        );
        let opts_zero = JunitSliceOptions {
            report: root.join("full.xml"),
            matches: vec![String::from("none")],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        let r_zero = evaluate_junit_slice(&opts_zero);
        assert!(!r_zero.ok);
        assert!(
            r_zero
                .format_text(&opts_zero.report, &opts_zero)
                .contains("0 tests matched")
        );

        let opts_all = JunitSliceOptions {
            report: root.join("full.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![String::from("c.py")],
            allow_skipped_reasons: vec![],
        };
        let r_all = evaluate_junit_slice(&opts_all);
        assert!(!r_all.ok);
        assert!(
            r_all
                .format_text(&opts_all.report, &opts_all)
                .contains("FAIL")
        );
        assert!(r_all.to_json().contains("\"ok\":false"));

        write_rel(&root, "empty.xml", "<testsuite/>");
        let opts_empty = JunitSliceOptions {
            report: root.join("empty.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: true,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        let r_empty = evaluate_junit_slice(&opts_empty);
        assert!(
            r_empty
                .format_text(&opts_empty.report, &opts_empty)
                .contains("0 tests")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn high_assurance_anti_tautology_holdout_universe_tripwires_smoke_fuzz()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("ha-at-hu-tsf");
        init_git(&root);

        assert_eq!(check_error_envelopes(&[]).1.len(), 1);
        assert_eq!(check_error_envelopes(&[root.join("missing")]).1.len(), 1);
        assert!(scan_error_envelope("panic: boom").contains(&"stack-trace"));
        assert!(scan_error_envelope("  at fn (app.js:12)").contains(&"stack-trace"));
        assert!(
            scan_error_envelope(concat!("-----BEGIN ", "RSA PRIVATE KEY-----"))
                .contains(&"credential-pattern")
        );
        assert!(
            scan_error_envelope(concat!("AKIA", "1234567890ABCDEF"))
                .contains(&"credential-pattern")
        );
        assert!(
            scan_error_envelope(concat!("sk_live_", "abcdefgh1234"))
                .contains(&"credential-pattern")
        );
        assert!(scan_error_envelope("api_key = 'supersecret99'").contains(&"credential-pattern"));

        assert_eq!(parse_semver("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1. 2.3"), None);

        write_rel(&root, "arr.json", "[]");
        write_rel(&root, "nofields.json", r#"{"version":"1.0.0"}"#);
        write_rel(
            &root,
            "badfield.json",
            r#"{"version":"bad","fields":{"a":123}}"#,
        );
        assert_ne!(
            check_wire_compat(
                &root.join("missing"),
                &root.join("arr.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("nofields.json"),
                &root.join("badfield.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );

        write_rel(
            &root,
            "wbase.json",
            r#"{"version":"1.0.0","additionalProperties":false,"fields":{"a":"string","b":{"type":"integer","required":false},"c":"boolean","d":"number","e":"array","f":"object"}}"#,
        );
        write_rel(
            &root,
            "whead.json",
            r#"{"version":"1.1.0","fields":{"b":{"type":"integer","required":true},"c":"string","g":{"type":"string","required":true}}}"#,
        );
        write_rel(&root, "payload.json", r#"{"b":1}"#);
        let wc_fail = check_wire_compat(
            &root.join("wbase.json"),
            &root.join("whead.json"),
            &WireCompatOptions {
                base_version: None,
                head_version: None,
                reader_cmd: Some(String::from("sh -c 'exit 1'")),
                payload_path: Some(root.join("payload.json")),
                ..WireCompatOptions::default()
            },
        );
        assert!(wc_fail.len() >= 3);
        let wc_ok_reader = check_wire_compat(
            &root.join("wbase.json"),
            &root.join("wbase.json"),
            &WireCompatOptions {
                base_version: Some(String::from("1.0.0")),
                head_version: Some(String::from("2.0.0")),
                reader_cmd: Some(String::from("sh -c 'cat >/dev/null'")),
                payload_path: None,
                ..WireCompatOptions::default()
            },
        );
        assert_eq!(wc_ok_reader.len(), 1);
        let wc_bad_payload = check_wire_compat(
            &root.join("wbase.json"),
            &root.join("wbase.json"),
            &WireCompatOptions {
                base_version: None,
                head_version: None,
                reader_cmd: Some(String::from("true")),
                payload_path: Some(root.join("missing.json")),
                ..WireCompatOptions::default()
            },
        );
        assert_ne!(wc_bad_payload, Vec::<String>::new());

        let schemes = vec![String::from("http"), String::from("https")];
        assert_eq!(check_ssrf_targets(&[], &schemes).1.len(), 1);
        for target in [
            "",
            "http:///",
            "http://localhost/",
            "http://foo.local/",
            "http://[::1]/",
            "http://[fe80::1]/",
            "http://[fc00::1]/",
            "http://[2001:db8::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://017700000001/",
            "http://2130706433/",
            "http://0.0.0.0/",
            "http://100.64.0.1/",
            "10.0.0.1",
            "http://169.254.169.254/",
        ] {
            assert!(
                ssrf_target_problem(target, &schemes).is_some(),
                "expected refuse {target}"
            );
        }
        assert!(ssrf_target_problem("https://[2606:4700::1111]/", &schemes).is_none());
        assert!(ssrf_target_problem("https://1.1.1.1/", &schemes).is_none());

        assert!(parse_budget_spec("bad").is_none());
        assert!(parse_budget_spec("=10").is_none());
        assert!(parse_budget_spec("a=0").is_none());
        assert_ne!(
            load_bundle_budget_config(&root.join("nope.toml")).2,
            Vec::<String>::new()
        );
        write_rel(&root, "bad_b.toml", "bad = [");
        assert_ne!(
            load_bundle_budget_config(&root.join("bad_b.toml")).2,
            Vec::<String>::new()
        );
        write_rel(
            &root,
            "b_cfg.toml",
            "total_max_bytes = -1\n[budgets]\n\"a.js\" = 0\n\"b.js\" = 100\n",
        );
        let (rules, _, errs) = load_bundle_budget_config(&root.join("b_cfg.toml"));
        assert_eq!(rules.len(), 1);
        assert_eq!(errs.len(), 2);
        write_rel(&root, "b_nottbl.toml", "budgets = 1\n");
        assert_ne!(
            load_bundle_budget_config(&root.join("b_nottbl.toml")).2,
            Vec::<String>::new()
        );
        assert_ne!(
            check_bundle_budget(&root, &[], None).1,
            Vec::<String>::new()
        );
        assert_ne!(
            check_bundle_budget(&root, &[(String::from("nope/*.js"), 10)], None).1,
            Vec::<String>::new()
        );
        write_rel(&root, "dist/a.js", "0123456789");
        assert_ne!(
            check_bundle_budget(&root, &[(String::from("dist/*.js"), 20)], Some(5)).1,
            Vec::<String>::new()
        );

        let py_cases = "\
@pytest.mark.skip()
def test_dec_skip():
    assert 1 == 2

@pytest.mark.skipif(True, reason='PROJ-1')
def test_allowed_skip():
    assert 1 == 2

def test_early():
    return
    assert 1 == 2

def test_call_skip():
    pytest.skip('no reason')

def test_const_and_eq():
    assert True
    self.assertEqual(x, x)

def test_mock_attr():
    assert m.called

def helper():
    pass
";
        let pf = check_python_tautologies("t.py", py_cases, &[]);
        assert!(pf.len() >= 5);

        let br_cases = "\
func TestGo(t *testing.T) {
    return
}
test.skip('ts skip', () => {
    expect(1).toBe(1);
});
test('mock only', () => {
    expect(fn).toHaveBeenCalled();
});
test('zero', () => {
    const x = 1;
});
#[test]
fn test_const() {
    assert!(true);
}
#[should_panic]
#[test]
fn test_panic() {
    panic!();
}
";
        let bf = check_brace_tautologies("t.ts", br_cases, &[]);
        assert!(bf.len() >= 5);

        write_rel(&root, "tests/ground-truth/gt.py", "def test_gt(): pass\n");
        write_rel(
            &root,
            "tests/test_dir.py",
            "def test_ok():\n    assert 1 + 1 == 2\n",
        );
        git_run(&root, &["add", "."]);
        git_run(&root, &["commit", "-m", "gt"]);
        write_rel(&root, "tests/ground-truth/gt.py", "def test_gt(): return\n");
        let at_rep = check_anti_tautology_paths(
            &[root.join("tests"), root.join("tests/ground-truth/gt.py")],
            Some(&root),
            &[],
            Some("HEAD"),
        );
        assert!(!at_rep.passed);
        assert!(at_rep.ground_truth_preserved >= 2);
        assert!(at_rep.format_text().contains("ground-truth-mutated"));
        assert!(at_rep.to_json().contains("\"passed\":false"));

        let ind_missing =
            check_oracle_independence(&root.join("nope1"), &root.join("nope2"), 0.75, 5);
        assert!(ind_missing.format_text().contains("red:"));
        assert!(ind_missing.to_json().contains("\"passed\":false"));

        write_rel(&root, "o.py", "def check():\n    assert 1 == 1\n");
        let vo_ok = verify_oracle(
            &root.join("o.py"),
            &[
                String::from("python3"),
                String::from("-B"),
                String::from("-c"),
                String::from("import o; o.check()"),
            ],
            &root,
        );
        assert!(vo_ok.passed, "{}", vo_ok.detail);
        assert!(vo_ok.format_text().contains("green"));
        assert!(vo_ok.to_json().contains("\"passed\":true"));
        let vo_green = verify_oracle(&root.join("o.py"), &[String::from("true")], &root);
        assert!(!vo_green.passed);
        let vo_fail = verify_oracle(&root.join("o.py"), &[String::from("false")], &root);
        assert!(!vo_fail.passed);
        assert!(!verify_oracle(&root.join("missing.py"), &[String::from("true")], &root).passed);
        write_rel(&root, "nomut.py", "x = 1\n");
        assert!(!verify_oracle(&root.join("nomut.py"), &[String::from("true")], &root).passed);

        assert!(!is_assertion_line(""));
        assert!(!is_assertion_line("# assert 1"));
        assert!(!is_assertion_line("import assert_lib"));
        let _ = fs::remove_file(root.join("tests/test_dir.py"));
        let tt = detect_test_tamper(&root, Some("HEAD"), None);
        assert!(tt.findings.iter().any(|f| f.deleted_file));
        assert!(tt.format_text().contains("(deleted test file)"));
        assert!(tt.to_json().contains("\"deleted_file\":true"));

        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::new(),
                    paths: vec![],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("/etc/passwd")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("missing.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None
                }
            )
            .exit_code,
            1
        );
        assert_eq!(holdout_verify(&root, None).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "s", None).exit_code, 1);

        write_rel(&root, "tests/h.py", "assert 1 == 2\n");
        write_rel(&root, "docs/features/s/verdict.json", "{}");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("tests/h.py")],
                    prove_red_cmd: Some(vec![String::from("true")]),
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("tests/h.py")],
                    prove_red_cmd: Some(vec![String::from("sh -c 'echo nope && exit 1'")]),
                    expect: Some(String::from("wanted")),
                    verdict_path: None,
                }
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s"),
                    paths: vec![String::from("tests/h.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: Some(String::from("docs/features/s/verdict.json")),
                }
            )
            .exit_code,
            0
        );
        assert_eq!(holdout_verify(&root, Some("wrong")).exit_code, 1);
        let _ = fs::remove_file(root.join("tests/h.py"));
        assert_eq!(holdout_verify(&root, Some("s")).exit_code, 1);
        assert_eq!(holdout_status(&root).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "wrong", None).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "s", Some("nope.md")).exit_code, 1);
        write_rel(&root, "dispute.md", "# dispute\n");
        assert_eq!(holdout_unlock(&root, "s", Some("dispute.md")).exit_code, 0);
        assert_eq!(holdout_status(&root).exit_code, 0);
        write_rel(&root, HOLDOUT_LOCK_REL, "not-json");
        assert_eq!(holdout_status(&root).exit_code, 1);

        write_rel(&root, "ticket.md", "# Ticket\n");
        write_rel(&root, "GLOSSARY.md", "# Glossary\n");
        write_rel(&root, "docs/adr/0001.md", "# ADR\n");
        write_rel(&root, "iface.d.ts", "export type X = number;\n");
        write_rel(&root, "mod.rs", "pub fn exported() {}\nfn private() {}\n");
        write_rel(&root, ".scratch/draft.rs", "pub fn nope() {}\n");
        assert_eq!(
            holdout_context(&root, "missing.md", None, None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(&root, "ticket.md", Some("missing.md"), None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(
                &root,
                "ticket.md",
                None,
                None,
                &[String::from(".scratch/draft.rs")]
            )
            .exit_code,
            1
        );
        assert_eq!(
            holdout_context(
                &root,
                "ticket.md",
                None,
                None,
                &[String::from("missing.rs")]
            )
            .exit_code,
            1
        );
        let ctx_ok = holdout_context(
            &root,
            "ticket.md",
            Some("GLOSSARY.md"),
            Some("docs/adr"),
            &[String::from("iface.d.ts"), String::from("mod.rs")],
        );
        assert_eq!(ctx_ok.exit_code, 0);
        assert!(ctx_ok.text.contains("pub fn exported()"));

        let not_git = temp_dir("not-git");
        let u_nogit = audit_universe(&not_git);
        assert_eq!(u_nogit.exit_code, 2);
        assert!(u_nogit.format_text().contains("not a git repository"));
        assert!(u_nogit.to_json().contains("not a git repository"));
        let _ = fs::remove_dir_all(&not_git);

        write_rel(
            &root,
            "guards/manifest.toml",
            "[universe]\npaths = [\"mod.rs\"]\n[[universe.group]]\nname = \"g1\"\npaths = [\"o.py\"]\n[[universe.excluded]]\npath = \"nomut.py\"\nreason = \"fixture\"\n[[universe.exclude_paths]]\npath = \"*\"\nreason = \"too broad\"\n[[universe.exclude_paths]]\npath = \"x.py\"\nreason = \"\"\n",
        );
        write_rel(
            &root,
            BINDING_REL,
            "## Architecture\n| Part | Paths |\n| --- | --- |\n| core | `src/**` |\n## Test paths\n- Tests: `tests/**`\n",
        );
        write_rel(
            &root,
            "ratchet.toml",
            "[[architecture.part]]\nname = \"p\"\npaths = [\"p/**\"]\n[coverage.c]\npaths = [\"c/**\"]\n",
        );
        let u_rep = audit_universe(&root);
        assert!(!u_rep.ok);
        assert!(u_rep.format_text().contains("config error"));
        assert!(u_rep.to_json().contains("\"ok\":false"));

        write_rel(
            &root,
            "docs/adr/0002-tw.md",
            "---\nstatus: accepted\ntripwires:\n  - kind: telemetry\n    metric: gate_p95_seconds\n    gate: test\n    op: \">=\"\n    threshold: 5.0\n    window_runs: 2\n  - kind: telemetry\n    metric: flake_rate\n    op: \">\"\n    threshold: 0.1\n  - kind: telemetry\n    metric: guard_denial_rate\n    op: \">\"\n    threshold: 0.1\n  - kind: telemetry\n    metric: custom_m\n    op: \"<\"\n    threshold: 10\n  - kind: telemetry\n    metric: missing_m\n    op: \"<=\"\n    threshold: 1\n  - kind: command\n    command: [\"sh\", \"-c\", \"exit 0\"]\n    expect_exit: 0\n  - kind: command\n    command: [\"sh\", \"-c\", \"exit 1\"]\n    expect_exit: 0\n  - kind: bogus\n---\n# ADR\n",
        );
        write_rel(
            &root,
            "docs/adr/0003-old.md",
            "---\nstatus: superseded\ntripwire:\n  kind: bogus\n---\n",
        );
        write_rel(
            &root,
            TIMING_LOG_REL,
            "{\"key\":\"test\",\"seconds\":6.0,\"exit\":0,\"tree\":\"t1\"}\n{\"key\":\"test\",\"seconds\":7.0,\"exit\":1,\"tree\":\"t1\"}\n{\"key\":\"test\",\"seconds\":8.0,\"exit\":1,\"tree\":\"t2\"}\n",
        );
        write_rel(
            &root,
            TELEMETRY_LOG_REL,
            "{\"kind\":\"guard\",\"decision\":\"deny\"}\n{\"metric\":\"custom_m\",\"value\":5}\n",
        );
        let ev_skip = evaluate_adr_tripwires(&root, false);
        assert!(render_tripwire_evaluations_text(&ev_skip).contains("[skipped]"));
        let ev_run = evaluate_adr_tripwires(&root, true);
        assert!(render_tripwire_evaluations_text(&ev_run).contains("[refuted]"));
        assert_ne!(ev_run[0].to_json_value().to_json(), "");
        let lb = check_loop_breaker(&root, Some("test"));
        assert_eq!(lb.len(), 1);
        assert!(render_loop_breaker_text(&lb).contains("loop-breaker: stop"));
        assert!(render_loop_breaker_text(&[]).contains("loop-breaker: green"));
        assert_ne!(lb[0].to_json_value().to_json(), "");

        assert_eq!(
            parse_load_target("POST http://127.0.0.1:80/x 201 {\"a\":1}")
                .map(|t| (t.method, t.expected_status)),
            Ok((String::from("POST"), Some(201)))
        );
        assert!(parse_load_target("ftp://x").is_err());
        assert!(parse_load_target("http://x bad").is_err());
        let bad_smoke = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: String::from("https://127.0.0.1:1/"),
                expected_status: None,
                body: None,
            }],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 1,
            timeout_secs: 0.1,
            until_stopped: None,
        });
        assert!(!bad_smoke.ok);
        assert!(bad_smoke.format_text().contains("load-smoke: red:"));
        assert!(bad_smoke.to_json().contains("\"ok\":false"));

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = std::sync::Arc::clone(&stop);
        let srv = thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                if stop_srv.load(Ordering::Relaxed) {
                    break;
                }
                let mut b = [0u8; 256];
                let _ = s.read(&mut b);
                let _ = s.write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        let target = LoadTarget {
            method: String::from("POST"),
            url: format!("http://{addr}/x"),
            expected_status: Some(201),
            body: Some(b"hi".to_vec()),
        };
        let ok_smoke = run_load_smoke(&LoadSmokeOptions {
            targets: vec![target],
            concurrency: 1,
            requests: None,
            seconds: 0.02,
            min_requests: 1,
            timeout_secs: 1.0,
            until_stopped: None,
        });
        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = srv.join();
        assert!(ok_smoke.ok);
        assert!(ok_smoke.format_text().contains("load-smoke: green"));

        assert!(same_url_place(
            "http://127.0.0.1:8080",
            "http://127.0.0.1:8080/"
        ));
        assert!(same_url_place(
            "https://127.0.0.1:8443/api?k=1",
            "https://127.0.0.1:8443/api?k=1"
        ));
        assert!(!same_url_place(
            "http://127.0.0.1:8080/health",
            "http://127.0.0.1:8080/api"
        ));
        let ready_t = parse_load_target("http://127.0.0.1:8080/health").ok();
        let api_t = parse_load_target("http://127.0.0.1:8080/api").ok();
        assert!(resolve_load_smoke_targets(Vec::new(), None, false).is_err());
        assert!(resolve_load_smoke_targets(Vec::new(), None, true).is_err());
        assert!(
            resolve_load_smoke_targets(Vec::new(), ready_t.as_ref(), true)
                .is_ok_and(|(ts, note)| ts.len() == 1 && note.is_some())
        );
        assert!(
            resolve_load_smoke_targets(
                ready_t.clone().into_iter().collect(),
                ready_t.as_ref(),
                false
            )
            .is_err_and(|(is_usage, msg)| !is_usage && msg.contains("--health-only"))
        );
        assert!(
            resolve_load_smoke_targets(api_t.into_iter().collect(), ready_t.as_ref(), false)
                .is_ok_and(|(ts, note)| ts.len() == 1 && note.is_none())
        );

        let fuzz_lister = run_parser_fuzz(
            &root,
            &ParserFuzzOptions {
                mode: ParserFuzzMode::Lister,
                timeout_secs: 2.0,
                extension: String::from(".txt"),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("echo 'f\t1\tcomment\tnotpresent'"),
                    String::from("{file}"),
                ],
            },
        );
        assert!(!fuzz_lister.ok);
        assert!(fuzz_lister.format_text().contains("parser-fuzz: red:"));
        assert!(fuzz_lister.to_json().contains("\"ok\":false"));
        assert_ne!(
            validate_lister_output("c", b"a\n", b"f\tbad\tcomment\ta\n"),
            Vec::<String>::new()
        );
        assert_ne!(
            validate_lister_output("c", b"a\n", b"f\t99\tcomment\ta\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            validate_lister_output("c", b"alpha\n", b"f\t1\tdoc\talpha\n"),
            Vec::<String>::new()
        );
        let fuzz_nondet = run_parser_fuzz(
            &root,
            &ParserFuzzOptions {
                mode: ParserFuzzMode::Parser,
                timeout_secs: 2.0,
                extension: String::from(".txt"),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    String::from("date +%N"),
                ],
            },
        );
        assert!(!fuzz_nondet.ok);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn remaining_edge_cases_for_full_coverage() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("rem-cov");
        assert_eq!(decode_xml_entities("&unknown;&amp;"), "&unknown;&");
        assert!(parse_xml_events("<a k = \"v\" />").is_ok());
        assert!(parse_xml_events("<a k=\"unterminated>").is_err());
        assert_eq!(path_to_posix(Path::new("../a/b")), "../a/b");
        assert_eq!(lexical_normalize(Path::new("./a/../b")), PathBuf::from("b"));
        let ghost = Path::new("/nonexistent/ratchet/cov/path");
        assert_eq!(canon_or_keep(ghost), ghost);
        write_rel(&root, "blocker", "x");
        assert!(!safe_atomic_write(&root.join("blocker/child.txt"), "x"));
        let mut walked = Vec::new();
        walk_files_recursive(&root.join("nope"), &mut walked);
        assert_eq!(walked.len(), 0);
        assert!(is_valid_iso_date("2026-01-31"));
        assert!(
            run_process_with_timeout(
                &[String::from("__ratchet_no_such_bin__")],
                &root,
                None,
                Duration::from_secs(1),
                &[],
            )
            .is_err()
        );

        let canon_root = canon_or_keep(&root);
        let abs_ghost = canon_root.join("missing_file.rs");
        assert_eq!(
            relative_coverage_path(&abs_ghost.to_string_lossy(), &[], &root),
            "missing_file.rs"
        );
        assert_eq!(
            relative_coverage_path("sub\\ghost.rs", &[], &root),
            "sub/ghost.rs"
        );
        let mut tallies = BTreeMap::new();
        assert_eq!(
            parse_cobertura_xml(
                "<coverage><classes><class filename=\"sub/ghost.rs\"><lines><line number=\"1\" hits=\"1\"/></lines></class></classes></coverage>",
                &root,
                &mut tallies
            ),
            Ok(1)
        );
        assert_eq!(
            parse_lcov(
                "DA:1,1\nBRDA:1,0,0,1\nSF:sub/ghost.rs\nDA:bad\nBRDA:bad\nend_of_record\n",
                &root,
                &mut tallies
            ),
            Ok(1)
        );
        let dummy_group = CoverageGroup {
            key: String::from("missing.group"),
            paths: vec![],
            line: Some(0.0),
            branch: None,
            absolute: false,
        };
        let mut dummy_tally = FileTally::default();
        dummy_tally.record_line("1", true);
        dummy_tally.sync();
        assert_eq!(
            raise_group_threshold_in_text("other = 1\n", &dummy_group, &dummy_tally),
            "other = 1\n"
        );
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[core.coverage.all]\npaths = [\"src/**\"]\nline = 10.0\n",
        );
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![root.join("no_report.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![String::from("src/**")],
                    ignore: vec![],
                }
            )
            .ok
        );

        assert!(parse_shard_spec("a/2").is_err());
        assert!(parse_shard_spec("1/b").is_err());
        assert!(parse_range_suffix(":1-2").is_none());
        let norm_items = normalize_mutation_items(
            &[
                String::from("src/a.rs"),
                String::from("src/a.rs:1-2"),
                String::from("src/b.rs:1-2"),
            ],
            &[],
            &[],
        );
        assert_eq!(norm_items, vec!["src/a.rs", "src/b.rs:1-2"]);
        write_rel(&root, "src/c.rs", "a\nb\nc\n");
        let weights = BTreeMap::from([(String::from("src/a.rs"), 5.0)]);
        assert!((mutation_item_cost("src/a.rs:1-2", &weights, &root) - 5.0).abs() < f64::EPSILON);
        assert!((mutation_item_cost("src/c.rs", &weights, &root) - 3.0).abs() < f64::EPSILON);
        let tied = run_mutation_plan(
            &root,
            &MutationPlanOptions {
                items: vec![String::from("src/z.rs"), String::from("src/a.rs")],
                includes: vec![],
                excludes: vec![],
                shard_index: 1,
                shard_total: 1,
                weights: BTreeMap::from([
                    (String::from("src/a.rs"), 2.0),
                    (String::from("src/z.rs"), 2.0),
                ]),
                balance: true,
                format: MutationPlanFormat::Csv,
                ..MutationPlanOptions::default()
            },
        );
        assert_eq!(tied.trim(), "src/a.rs,src/z.rs");

        let (_, reg_empty_probs) = parse_mutation_register("");
        assert_eq!(reg_empty_probs.len(), 0);
        let (_, reg_bad_probs) = parse_mutation_register(
            "[[survivor]]\nidentity = \"x\"\nfunction_hash = \"bad\"\nreason = \"short\"\ndate = \"nope\"\n",
        );
        assert_eq!(reg_bad_probs.len(), 1);
        assert!(!opens_unit("  indented"));
        assert!(parse_pos_pair(Some(&JsonValue::Array(vec![JsonValue::I64(1)]))).is_none());
        let (pm, _) = parse_neutral_mutants(
            "\n{\"file\":\"src/c.rs\",\"mutator\":\"Op\",\"replacement\":\"x\",\"start\":[1,1],\"status\":\"killed\",\"killed_by\":\"tests/bb/t.py\"}\n",
            &root,
        );
        assert_eq!(pm.len(), 1);
        assert_eq!(changed_mutation_scope(&root, None, false).len(), 0);
        assert_eq!(changed_mutation_scope(&root, None, true).len(), 0);
        fs::create_dir_all(root.join("dir_reg"))?;
        let mut_dir_err = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: None,
                register_path: Some(root.join("dir_reg")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!mut_dir_err.ok);
        let mut_miss_reg = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: None,
                register_path: Some(root.join("nope_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(!mut_miss_reg.ok);
        write_rel(&root, "good_reg.toml", "");
        write_rel(
            &root,
            "mutants.jsonl",
            "{\"file\":\"src/c.rs\",\"mutator\":\"Op\",\"replacement\":\"x\",\"start\":[1,1],\"status\":\"killed\",\"killed_by\":[\"tests/bb/t.py\"]}\n",
        );
        let mut_bb = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: Some(root.join("mutants.jsonl")),
                mutants_stdin: None,
                register_path: Some(root.join("good_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![String::from("tests/bb")],
                min_black_box_kill_rate: Some(0.5),
            },
        );
        assert!(mut_bb.ok);
        assert_eq!(mut_bb.split.black_box_killed, 1);
        let mut_none = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: None,
                register_path: Some(root.join("good_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(mut_none.ok);

        write_rel(&root, "bad.xml", "<broken");
        assert!(count_tests_in_report(&root.join("bad.xml")).is_err());
        write_rel(&root, "bad.json", "{broken");
        assert!(count_tests_in_report(&root.join("bad.json")).is_err());
        write_rel(&root, "vitest_total.json", r#"{"numTotalTests":7}"#);
        assert_eq!(
            count_tests_in_report(&root.join("vitest_total.json")),
            Ok(7)
        );
        write_rel(&root, THRESHOLDS_REL, "[tests]\nother = 1\n");
        write_test_floor(&root, 9);
        assert!(fs::read_to_string(root.join(THRESHOLDS_REL))?.contains("count = 9"));
        write_rel(&root, THRESHOLDS_REL, "");
        write_test_floor(&root, 4);
        assert!(fs::read_to_string(root.join(THRESHOLDS_REL))?.contains("count = 4"));

        write_rel(
            &root,
            "skip.xml",
            "<testsuite><testcase name=\"t1\"><skipped message=\"ticket-1\"/></testcase><testcase name=\"t2\"><skipped message=\"other\"/></testcase><testcase name=\"t3\"><failure message=\"boom\"/></testcase></testsuite>",
        );
        let js_opts = JunitSliceOptions {
            report: root.join("skip.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: true,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![String::from("ticket-1")],
        };
        let js_rep = evaluate_junit_slice(&js_opts);
        assert!(!js_rep.ok);
        assert!(
            js_rep
                .format_text(&js_opts.report, &js_opts)
                .contains("SKIPPED")
        );
        let mut js_err_rep = js_rep;
        js_err_rep.error = Some(String::from("io fail"));
        assert!(js_err_rep.to_json().contains("io fail"));

        assert!(scan_error_envelope("Traceback (most recent call last):").contains(&"stack-trace"));
        assert!(scan_error_envelope("File \"a.py\", line 12").contains(&"stack-trace"));
        assert!(scan_error_envelope("at /home/alice/app.py").contains(&"internal-path"));
        assert!(
            scan_error_envelope("Authorization: Bearer abcdef123456")
                .contains(&"credential-pattern")
        );
        assert!(
            scan_error_envelope("mysecret=12345678 secret=12345678")
                .contains(&"credential-pattern")
        );
        write_rel(&root, "leak.txt", "panic: boom /home/alice/x");
        assert_eq!(check_error_envelopes(&[root.join("leak.txt")]).1.len(), 1);

        write_rel(&root, "bad_wire.json", "{nope");
        assert!(load_json_object(&root.join("bad_wire.json"), "x").is_err());
        write_rel(
            &root,
            "bad_base_ver.json",
            r#"{"version":"nope","fields":{"a":"string"}}"#,
        );
        write_rel(
            &root,
            "good_ver.json",
            r#"{"version":"1.0.0","fields":{"a":"string"}}"#,
        );
        write_rel(
            &root,
            "bad_field_ok_ver.json",
            r#"{"version":"1.0.0","fields":{"a":1}}"#,
        );
        assert_ne!(
            check_wire_compat(
                &root.join("bad_base_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("bad_field_ok_ver.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions {
                    reader_cmd: Some(String::from("sh -c 'echo err >&2; exit 1'")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &root.join("good_ver.json"),
                &root.join("good_ver.json"),
                &WireCompatOptions {
                    reader_cmd: Some(String::from("__ratchet_no_such_bin__")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );

        let schemes = vec![String::from("http"), String::from("https")];
        assert!(ssrf_target_problem("http://0x7f000001/", &schemes).is_some());
        assert!(ssrf_target_problem("ftp://example.com/", &schemes).is_some());
        assert_eq!(
            check_ssrf_targets(&[String::from("http://127.0.0.1/")], &schemes)
                .1
                .len(),
            1
        );
        write_rel(&root, "dist/big.js", "0123456789");
        write_rel(
            &root,
            "ok_bud.toml",
            "total_max_bytes = 50\n[budgets]\n\"dist/*.js\" = 20\n",
        );
        assert_eq!(
            load_bundle_budget_config(&root.join("ok_bud.toml")).1,
            Some(50)
        );
        assert_eq!(
            check_bundle_budget(&root, &[(String::from("dist/*.js"), 5)], None)
                .1
                .len(),
            1
        );

        let ind_red = IndependenceResult {
            oracle: String::from("o.py"),
            impl_path: String::from("i.py"),
            passed: false,
            similarity: 0.9,
            max_similarity: 0.5,
            mode: String::from("tokens"),
            error: None,
        };
        assert!(ind_red.format_text().contains("oracle duplicates"));
        let py_extra = "\
@pytest.mark.skip(reason='PROJ-1')
def test_skip_ok():
    assert 1 == 2

def test_self_var():
    x = 1
    assert x == x
    self.assertEqual(f('a,b', [1, 2]), f('a,b', [1, 2]))
";
        let py_f = check_python_tautologies("t.py", py_extra, &[String::from("PROJ-1")]);
        assert!(py_f.iter().any(|f| f.detail == "self-comparison assertion"));
        assert!(
            py_f.iter()
                .any(|f| f.detail == "self-comparison in assertEqual()")
        );
        assert_eq!(extract_brace_body_from("{ \"a\\\"b\" ", 0), " \"a\\\"b\" ");
        write_rel(
            &root,
            "tests/brace.rs",
            "#[test]\nfn t() {\n    let s = \"a\\\"b\";\n    assert_eq!(s, s);\n}\n",
        );
        fs::create_dir_all(root.join("tests/unreadable.rs"))?;
        let outside = temp_dir("outside-at");
        write_rel(
            &outside,
            "out.rs",
            "#[test]\nfn t() { assert_eq!(x, x); }\n",
        );
        let at_brace = check_anti_tautology_paths(
            &[
                root.join("tests"),
                root.join("tests/missing.rs"),
                outside.join("out.rs"),
            ],
            Some(&root),
            &[],
            None,
        );
        assert!(!at_brace.passed);
        write_rel(&root, "empty_a.py", "");
        write_rel(&root, "short_a.py", "x = \"hi\\\"there\"");
        let ind_empty =
            check_oracle_independence(&root.join("empty_a.py"), &root.join("short_a.py"), 0.5, 5);
        assert!(ind_empty.passed);
        write_rel(&outside, "ext_o.py", "def f():\n    return 1 == 1\n");
        let vo_ext = verify_oracle(
            &outside.join("ext_o.py"),
            &[
                String::from("sh"),
                String::from("-c"),
                String::from("grep -q '==' ext_o.py"),
            ],
            &root,
        );
        assert!(vo_ext.passed);
        let _ = fs::remove_dir_all(&outside);

        let tt_nogit = detect_test_tamper(&root, None, None);
        assert!(tt_nogit.base.is_none());
        assert!(tt_nogit.format_text().contains("test-tamper: none"));

        assert_eq!(holdout_status(&root).exit_code, 0);
        write_rel(&root, "h.py", "assert True\n");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s1"),
                    paths: vec![String::from("h.py")],
                    prove_red_cmd: Some(vec![String::from("__ratchet_no_such_bin__")]),
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            1
        );
        write_rel(&root, "docs/features/s1/verdict.json", "[]");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s1"),
                    paths: vec![String::from("h.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            0
        );
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s1"),
                    paths: vec![String::from("h.py")],
                    prove_red_cmd: None,
                    expect: None,
                    verdict_path: None,
                }
            )
            .exit_code,
            0
        );
        let _ = fs::remove_file(root.join("h.py"));
        assert_eq!(holdout_verify(&root, None).exit_code, 1);
        assert_eq!(holdout_unlock(&root, "s1", None).exit_code, 0);
        assert_eq!(
            holdout_context(&root, "missing.md", None, None, &[]).exit_code,
            1
        );
        write_rel(&root, "ticket.md", "# T\n");
        assert_eq!(
            holdout_context(&root, "ticket.md", Some("nope.md"), None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(&root, "ticket.md", None, None, &[String::from("nope.rs")]).exit_code,
            1
        );

        assert!(YamlVal::Num(1.0).as_str().is_none());
        assert!(YamlVal::Str(String::from("x")).as_f64().is_none());
        assert!(YamlVal::Str(String::from("x")).as_map().is_none());
        assert!(YamlVal::Str(String::from("x")).as_list().is_none());
        assert_eq!(parse_adr_frontmatter("---\nno closing").len(), 0);
        write_rel(
            &root,
            "docs/adr/0002-extra.md",
            "---\n# comment\n\ntripwire:\n  kind: command\n  timeout: 5\n  command:\n    - \"__ratchet_no_such_bin__\"\ntripwires:\n  - kind: telemetry\n    metric: gate_duration_seconds\n    gate: missing\n    op: \"<=\"\n    threshold: 5\n  - kind: telemetry\n    metric: gate_duration_seconds\n    gate: g1\n    op: \"<=\"\n    threshold: 5\n  - kind: telemetry\n    metric: \"\"\n  - kind: command\n    command: []\nempty_sec:\n---\n",
        );
        fs::create_dir_all(root.join("docs/adr/dir_skip.md"))?;
        write_rel(
            &root,
            TIMING_LOG_REL,
            "{\"kind\":\"meta\"}\n{\"key\":\"g1\",\"exit\":0,\"seconds\":2.0}\n",
        );
        let evs = evaluate_adr_tripwires(&root, true);
        assert!(evs.iter().any(|e| e.status == "error"));
        assert!(evs.iter().any(|e| e.status == "no_data"));
        assert!(evs.iter().any(|e| e.status == "tripped"));
        let non_map = eval_tripwire_entry(
            "a.md",
            &YamlVal::Str(String::from("bad")),
            &[],
            &root,
            false,
        );
        assert_eq!(non_map.status, "error");
        assert_eq!(check_loop_breaker(&root, None).len(), 0);

        let bad_host = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: String::from("http://nonexistent.invalid:80/"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 1,
            timeout_secs: 0.2,
            until_stopped: None,
        });
        assert!(!bad_host.ok);
        let closed_l = TcpListener::bind("127.0.0.1:0")?;
        let closed_addr = closed_l.local_addr()?;
        drop(closed_l);
        let conn_ref = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{closed_addr}/"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 1,
            timeout_secs: 0.2,
            until_stopped: None,
        });
        assert!(!conn_ref.ok);

        let err_l = TcpListener::bind("127.0.0.1:0")?;
        let err_addr = err_l.local_addr()?;
        let err_srv = thread::spawn(move || {
            for (idx, mut s) in err_l.incoming().take(2).flatten().enumerate() {
                let mut b = [0u8; 256];
                let _ = s.read(&mut b);
                if idx == 0 {
                    let _ = s.write_all(b"GARBAGE\r\n");
                } else {
                    let _ = s.write_all(b"HTTP/1.1 500 Err\r\nContent-Length: 0\r\n\r\n");
                }
            }
        });
        let bad_resp = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{err_addr}/"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: Some(2),
            seconds: 1.0,
            min_requests: 1,
            timeout_secs: 1.0,
            until_stopped: None,
        });
        let _ = err_srv.join();
        assert!(!bad_resp.ok);

        assert_ne!(
            validate_lister_output("c", b"a\n", b"bad\trow\n"),
            Vec::<String>::new()
        );
        assert!(
            !run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 0.02,
                    extension: String::from(".txt"),
                    command: vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("exec sleep 1"),
                        String::from("_"),
                        String::from("{file}"),
                    ],
                }
            )
            .ok
        );
        assert!(
            !run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 1.0,
                    extension: String::from(".txt"),
                    command: vec![String::from("__ratchet_no_such_bin__")],
                }
            )
            .ok
        );

        init_git(&root);
        write_rel(&root, "src/p.rs", "pub fn p() {}\n");
        write_rel(&root, "src/ex.rs", "pub fn ex() {}\n");
        write_rel(
            &root,
            "tests/test_x.py",
            "def test_x():\n    assert 1 == 1\n    assert 2 == 2\n",
        );
        write_rel(
            &root,
            FLAGS_REL,
            "| Flag | Owner |\n| --- | --- |\n| `f1` | a |\n",
        );
        write_rel(&root, "docs/adr/0009-ret.md", "# ADR\nKeep line\n");
        write_rel(
            &root,
            BINDING_REL,
            "## Test paths\n- Tests: `tests/**`\n\n## Invariant\n| Sources | Tests | Reason |\n| --- | --- | --- |\n| `other/**` | `tests/test_x.py` | r |\n",
        );
        git_run(
            &root,
            &[
                "add",
                "src/p.rs",
                "src/ex.rs",
                "tests/test_x.py",
                FLAGS_REL,
                "docs/adr/0009-ret.md",
                BINDING_REL,
            ],
        );
        git_run(&root, &["commit", "-m", "init"]);
        write_rel(&root, "src/p.rs", "pub fn p() { let _ = 1; }\n");
        let _ = fs::remove_file(root.join("src/p.rs"));
        let _ = changed_mutation_scope(&root, Some("HEAD"), true);
        write_rel(&root, "src/p.rs", "pub fn p() { let _ = 2; }\n");
        let _ = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        write_rel(
            &root,
            "docs/adr/0009-ret.md",
            "# ADR\nKeep line\n- Retires: old api\n",
        );
        assert!(find_retirement_authority(&root, "HEAD").is_some());
        write_rel(
            &root,
            "tests/test_x.py",
            "def test_x():\n    assert 1 == 1\n",
        );
        assert_eq!(
            run_test_stability(
                &root,
                &TestStabilityOptions {
                    runs: 1,
                    seeds: vec![1],
                    base: Some(String::from("HEAD")),
                    changed: true,
                    suites: vec![],
                    command: vec![String::from("true")],
                }
            )
            .exit_code,
            0
        );
        git_run(&root, &["add", "tests/test_x.py"]);
        git_run(&root, &["commit", "-m", "drop assert"]);
        let tt_del = detect_test_tamper(&root, Some("HEAD~1"), Some("HEAD"));
        assert_eq!(tt_del.findings.len(), 1);
        assert!(tt_del.format_text().contains("tests/test_x.py:"));

        write_rel(&root, "guards/manifest.toml", "bad = [");
        write_rel(&root, THRESHOLDS_REL, "bad = [");
        write_rel(&root, "ratchet.toml", "bad = [");
        assert!(!audit_universe(&root).ok);
        write_rel(
            &root,
            "guards/manifest.toml",
            "[universe]\nexcluded = \"bad\"\n[[universe.group]]\npaths = [\"none/**\"]\n[[universe.exclude_paths]]\npattern = \"src/ex.rs\"\nreason = \"gen\"\n",
        );
        write_rel(&root, THRESHOLDS_REL, "");
        write_rel(
            &root,
            "ratchet.toml",
            "[[architecture.part]]\npath = \"src/p.rs\"\n[coverage.empty]\npaths = 123\n",
        );
        let uni = audit_universe(&root);
        assert_ne!(uni.excluded.len(), 0);

        assert_eq!(decode_xml_entities("a & b"), "a & b");
        assert!(parse_xml_attrs("k=\"v\" ").is_ok());
        assert!(parse_xml_attrs("k=\"unterminated").is_err());
        assert_eq!(
            relative_coverage_path("/other/outside/x.rs", &[], &root),
            "/other/outside/x.rs"
        );
        let mut t2 = BTreeMap::new();
        assert_eq!(
            parse_cobertura_xml(
                "<coverage><line number=\"1\" hits=\"1\"/></coverage>",
                &root,
                &mut t2
            ),
            Ok(0)
        );
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[core.coverage.all]\npaths = [\"src/p.rs\"]\nline = 10.0\nbranch = 10.0\n",
        );
        fs::write(root.join("bad_utf8.lcov"), [0xff, 0xfe])?;
        assert!(
            !evaluate_coverage_groups(
                &root,
                &CoverageOptions {
                    reports: vec![root.join("bad_utf8.lcov")],
                    write_back: false,
                    check_unrecorded: false,
                    only: vec![],
                    ignore: vec![],
                }
            )
            .ok
        );
        write_rel(&root, "ok_cov.lcov", "SF:src/p.rs\nDA:1,1\nend_of_record\n");
        let cov_only_ok = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![root.join("ok_cov.lcov")],
                write_back: false,
                check_unrecorded: false,
                only: vec![String::from("src/p.rs")],
                ignore: vec![],
            },
        );
        assert!(cov_only_ok.ok);
        write_rel(&root, "empty_suite.xml", "<testsuite/>");
        let js_zero_opts = JunitSliceOptions {
            report: root.join("empty_suite.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        assert!(
            evaluate_junit_slice(&js_zero_opts)
                .format_text(&js_zero_opts.report, &js_zero_opts)
                .contains('*')
        );

        assert_eq!(
            scan_error_envelope(concat!(
                "panic:nospace File \"a.py\", line x foo/home/x bearer short bearer:x mybearer abcdef123456 ",
                "AKIA",
                "short ",
                "sk_live_",
                "123 my",
                "sk_live_",
                "abcdefgh1234 secret=short secret foo"
            )),
            Vec::<&str>::new()
        );
        assert!(scan_error_envelope("/home/alice/start.py").contains(&"internal-path"));
        write_rel(&root, "no_budgets.toml", "total_max_bytes = 10\n");
        assert_eq!(
            load_bundle_budget_config(&root.join("no_budgets.toml")).1,
            Some(10)
        );

        assert!(is_allowed_skip_reason("owner:alice", &[]));
        assert!(is_allowed_skip_reason(
            "custom_allow",
            &[String::from("custom_allow")]
        ));
        let py_ok_eq = "def test_ok_eq():\n    self.assertEqual(x, y)\n";
        assert_eq!(check_python_tautologies("ok.py", py_ok_eq, &[]).len(), 0);
        assert_eq!(
            extract_brace_body_from("{ if true { 1 } }", 0),
            " if true { 1 } "
        );
        fs::write(root.join("tests/bad_utf8.rs"), [0xff, 0xfe])?;
        let _ =
            check_anti_tautology_paths(&[root.join("tests/bad_utf8.rs")], Some(&root), &[], None);
        let ind_zero =
            check_oracle_independence(&root.join("empty_a.py"), &root.join("empty_a.py"), 0.5, 5);
        assert!(ind_zero.passed);

        assert_eq!(
            holdout_context(&root, "../escape.md", None, None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(&root, "ticket.md", Some("../escape.md"), None, &[]).exit_code,
            1
        );
        assert_eq!(
            holdout_context(
                &root,
                "ticket.md",
                None,
                None,
                &[String::from("../escape.rs")]
            )
            .exit_code,
            1
        );

        write_rel(
            &root,
            BINDING_REL,
            "## Invariant\n| Sources | Tests | Reason |\n| --- | --- | --- |\n| `src/**` | `tests/missing_inv.py` | r |\n",
        );
        let _ = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        fs::create_dir_all(root.join("docs/adr/0000-dir.md"))?;
        let _ = find_retirement_authority(&root, "HEAD");

        let bare_root = temp_dir("bare-uni-adr");
        assert_eq!(evaluate_adr_tripwires(&bare_root, false).len(), 0);
        init_git(&bare_root);
        write_rel(&bare_root, "src/u.rs", "pub fn u() {}\n");
        write_rel(
            &bare_root,
            "guards/manifest.toml",
            "[universe]\n[[universe.group]]\npaths = []\n",
        );
        git_run(&bare_root, &["add", "src/u.rs", "guards/manifest.toml"]);
        git_run(&bare_root, &["commit", "-m", "u"]);
        let _ = audit_universe(&bare_root);
        write_rel(
            &bare_root,
            "guards/manifest.toml",
            "[universe]\npaths = [\"src/**\"]\n",
        );
        write_rel(&bare_root, "ratchet.toml", "[architecture]\n");
        assert!(audit_universe(&bare_root).ok);
        write_rel(
            &bare_root,
            "docs/adr/0001-yaml.md",
            "---\nno_colon_top\ntripwires:\n  -\n    no_colon_inner\n    kind: telemetry\n    metric: guard_denial_rate\n    op: \">\"\n    threshold: 0.5\n---\n",
        );
        write_rel(&bare_root, TIMING_LOG_REL, "{}\n");
        let _ = evaluate_adr_tripwires(&bare_root, false);
        assert_eq!(check_loop_breaker(&bare_root, None).len(), 0);
        let _ = fs::remove_dir_all(&bare_root);

        assert!(cov_only_ok.to_json().contains("core.coverage.all"));
        let doc_cov = parse_toml("[tests]\ncount = 5\n[core.coverage.a]\npaths = [\"src/**\"]\n")
            .unwrap_or_default();
        assert_eq!(load_coverage_groups(&doc_cov).len(), 1);
        let grp_up = CoverageGroup {
            key: String::from("core.coverage.a"),
            paths: vec![],
            line: Some(10.0),
            branch: None,
            absolute: false,
        };
        let raised = raise_group_threshold_in_text(
            "[core.coverage.a]\nline = 10.0\n",
            &grp_up,
            &dummy_tally,
        );
        assert!(raised.contains("line = 100.0"));
        assert!((KillSplit::ratio(0, 0) - 0.0).abs() < f64::EPSILON);
        assert!(mut_bb.format_text().contains("mutation: green"));
        let mut_noreg_stdin = evaluate_mutation_survivors(
            &root,
            &MutationSurvivorsOptions {
                tool: None,
                mutants_path: None,
                mutants_stdin: Some(String::from(
                    "{\"file\":\"src/c.rs\",\"mutator\":\"Op\",\"replacement\":\"x\",\"start\":[1,1],\"status\":\"killed\"}\n",
                )),
                register_path: Some(root.join("no_such_reg.toml")),
                only: vec![],
                black_box_prefixes: vec![],
                min_black_box_kill_rate: None,
            },
        );
        assert!(mut_noreg_stdin.ok);

        write_rel(&root, "src/p.rs", "pub fn p() { let _ = 99; }\n");
        let _ = run_changed_tests(
            &root,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        let _ = fs::remove_file(root.join(BINDING_REL));

        write_rel(
            &root,
            "one_case.xml",
            "<testsuite><testcase name=\"t1\"/></testsuite>",
        );
        assert_eq!(count_tests_in_report(&root.join("one_case.xml")), Ok(1));
        write_rel(&root, THRESHOLDS_REL, "[tests]\nother = 1\n");
        assert!(read_recorded_test_floor(&root).is_none());
        write_rel(&root, THRESHOLDS_REL, "[other]\na = 1\n");
        write_test_floor(&root, 12);
        assert_eq!(read_recorded_test_floor(&root), Some(12));
        write_rel(&root, "docs/adr/0009-ret.md", "# ADR\nKeep line\n");
        assert!(find_retirement_authority(&root, "HEAD").is_none());
        let tc_drop = evaluate_test_counts(
            &root,
            &TestCountsOptions {
                head: None,
                reports: vec![root.join("one_case.xml")],
                base_count: Some(5),
                base: Some(String::from("HEAD")),
                write_back: false,
            },
        );
        assert_eq!(tc_drop.exit_code, 1);

        let stab_fail = run_test_stability(
            &root,
            &TestStabilityOptions {
                runs: 1,
                seeds: vec![1],
                base: None,
                changed: false,
                suites: vec![],
                command: vec![String::from("false")],
            },
        );
        assert_ne!(stab_fail.exit_code, 0);

        let js_pass_opts = JunitSliceOptions {
            report: root.join("one_case.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: false,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        assert!(
            evaluate_junit_slice(&js_pass_opts)
                .format_text(&js_pass_opts.report, &js_pass_opts)
                .contains("green:")
        );
        let js_skip_ok = JunitSliceOptions {
            report: root.join("one_case.xml"),
            matches: vec![],
            allow_skipped: false,
            check_skipped: true,
            allow_skipped_prefixes: vec![],
            allow_skipped_reasons: vec![],
        };
        assert!(
            evaluate_junit_slice(&js_skip_ok)
                .format_text(&js_skip_ok.report, &js_skip_ok)
                .contains("0 unexpected skipped")
        );

        assert!(parse_numeric_ip("not-a-number").is_none());
        assert!(
            TautologyFinding::new("a.py", 5, KIND_ZERO_ASSERTION, "t", "d")
                .format_text()
                .contains("a.py:5")
        );
        assert!(
            AntiTautologyReport {
                passed: true,
                ground_truth_preserved: 0,
                findings: vec![],
            }
            .format_text()
            .contains("anti-tautology: green")
        );
        assert!(
            IndependenceResult {
                oracle: String::from("o.py"),
                impl_path: String::from("i.py"),
                passed: true,
                similarity: 0.1,
                max_similarity: 0.5,
                mode: String::from("tokens"),
                error: None,
            }
            .format_text()
            .contains("oracle-independence: green")
        );
        let py_more =
            "def test_zero():\n    x = 1\n\ndef test_assert_true():\n    self.assertTrue(x)\n";
        assert_eq!(check_python_tautologies("m.py", py_more, &[]).len(), 1);
        let _ = check_anti_tautology_paths(&[root.join("tests/test_x.py")], None, &[], None);
        write_rel(
            &root,
            "tok_a.py",
            "def f(x):\n    if x > 123.4:\n        return x + 1\n    return 0\n",
        );
        write_rel(
            &root,
            "tok_b.py",
            "def g(y):\n    while y < 9.5:\n        y = y + 2\n    return y\n",
        );
        assert!(
            check_oracle_independence(&root.join("tok_a.py"), &root.join("tok_b.py"), 0.99, 5)
                .passed
        );

        let tt_clean = detect_test_tamper(&root, Some("HEAD"), None);
        assert_eq!(tt_clean.format_text(), "test-tamper: none\n");

        write_rel(&root, "h2.py", "assert True\n");
        assert_eq!(
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: String::from("s2"),
                    paths: vec![String::from("h2.py")],
                    prove_red_cmd: Some(vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("echo FAIL; exit 1"),
                    ]),
                    expect: Some(String::from("FAIL")),
                    verdict_path: None,
                }
            )
            .exit_code,
            0
        );
        assert_eq!(holdout_verify(&root, None).exit_code, 0);
        write_rel(&root, "h2.py", "assert False\n");
        assert_eq!(holdout_verify(&root, None).exit_code, 1);

        let uni_clean = temp_dir("uni-clean");
        init_git(&uni_clean);
        write_rel(&uni_clean, "src/ok.rs", "pub fn ok() {}\n");
        write_rel(
            &uni_clean,
            THRESHOLDS_REL,
            "[core.coverage.a]\npaths = [\"src/**\"]\nline = 10.0\n",
        );
        git_run(&uni_clean, &["add", "src/ok.rs", THRESHOLDS_REL]);
        git_run(&uni_clean, &["commit", "-m", "ok"]);
        let uni_ok = audit_universe(&uni_clean);
        assert!(uni_ok.ok);
        assert!(uni_ok.format_text().contains("universe: ok"));
        write_rel(
            &uni_clean,
            "guards/manifest.toml",
            "[universe]\ngroup = [1]\n",
        );
        let _ = audit_universe(&uni_clean);
        assert!(resolve_base_commit(&uni_clean, None).is_some());
        assert!(find_retirement_authority(&uni_clean, "HEAD").is_none());
        assert!(load_mutation_weights(&uni_clean.join("missing_w.json")).is_err());
        assert_eq!(
            parse_budget_spec("dist/*.js=50"),
            Some((String::from("dist/*.js"), 50))
        );
        write_rel(
            &uni_clean,
            BINDING_REL,
            "## Tests\n| Sources | Suite | Tests |\n| --- | --- | --- |\n| `other/**` | s | `tests/**` |\n",
        );
        write_rel(&uni_clean, "src/ok.rs", "pub fn ok() { let _ = 1; }\n");
        let ct_none = run_changed_tests(
            &uni_clean,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        assert!(ct_none.messages[0].contains("no impacted test files"));
        assert!(ct_none.to_json().contains("\"base\":"));
        let _ = fs::remove_file(uni_clean.join(BINDING_REL));
        let _ = run_changed_tests(
            &uni_clean,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                ..ChangedTestsOptions::default()
            },
        );
        let _ = fs::remove_dir_all(&uni_clean);

        assert_eq!(shlex_split("\"abc\\"), vec!["abc"]);
        assert_eq!(shlex_split("abc\\"), vec!["abc"]);
        assert_eq!(shlex_split("a  b "), vec!["a", "b"]);
        assert_eq!(extract_backticked("`` `a`"), vec!["a"]);
        let mut t3 = BTreeMap::new();
        assert_eq!(
            parse_cobertura_xml(
                "<coverage><sources><source>  </source></sources></coverage>",
                &root,
                &mut t3
            ),
            Ok(0)
        );
        assert_eq!(parse_lcov("\nTN\n", &root, &mut t3), Ok(0));
        assert_eq!(strip_c_comments("/* open"), "       ");
        assert_eq!(strip_c_comments("\"\\é\" // c"), "\"\\é\"     ");
        assert!(is_allowed_skip_reason("café owner:alice", &[]));
        write_rel(
            &root,
            "mixed_w.jsonl",
            "bad\n{\"item\":\"a\",\"weight\":2}\n",
        );
        assert!(load_mutation_weights(&root.join("mixed_w.jsonl")).is_ok());

        let del_repo = temp_dir("del-hunk");
        init_git(&del_repo);
        write_rel(&del_repo, "src/d.rs", "line1\nline2\n");
        git_run(&del_repo, &["add", "src/d.rs"]);
        git_run(&del_repo, &["commit", "-m", "d"]);
        write_rel(&del_repo, "src/d.rs", "line1\n");
        let _ = changed_mutation_scope(&del_repo, Some("HEAD"), true);
        let _ = fs::remove_dir_all(&del_repo);

        assert_eq!(
            evaluate_test_counts(
                &root,
                &TestCountsOptions {
                    head: Some(12),
                    reports: vec![],
                    base_count: Some(12),
                    base: Some(String::from("HEAD")),
                    write_back: false,
                }
            )
            .exit_code,
            0
        );
        assert_eq!(split_top_level_args("a, "), vec!["a"]);
        assert_eq!(
            check_brace_tautologies("ok.rs", "#[test]\nfn t() { assert_eq!(a, b); }\n", &[]).len(),
            0
        );
        write_rel(&root, "tests/notes.md", "plain markdown\n");
        let _ = check_anti_tautology_paths(&[root.join("tests")], Some(&root), &[], None);

        let hc_repo = temp_dir("hc-nogloss");
        write_rel(&hc_repo, "ticket.md", "# T\n");
        fs::create_dir_all(hc_repo.join("docs/adr"))?;
        fs::write(hc_repo.join("docs/adr/bad.md"), [0xff, 0xfe])?;
        assert_eq!(
            holdout_context(&hc_repo, "ticket.md", None, Some("docs/adr"), &[]).exit_code,
            0
        );
        let _ = fs::remove_dir_all(&hc_repo);

        let uni_edge = temp_dir("uni-edge");
        init_git(&uni_edge);
        write_rel(&uni_edge, "src/e.rs", "pub fn e() {}\n");
        write_rel(
            &uni_edge,
            THRESHOLDS_REL,
            "[core.coverage.empty]\npaths = []\n",
        );
        write_rel(
            &uni_edge,
            BINDING_REL,
            "## Architecture\n| Part | Paths |\n| --- | --- |\n| p | no_backticks |\n",
        );
        write_rel(
            &uni_edge,
            "ratchet.toml",
            "[[architecture.part]]\npaths = []\n",
        );
        git_run(&uni_edge, &["add", "."]);
        git_run(&uni_edge, &["commit", "-m", "e"]);
        let _ = audit_universe(&uni_edge);
        let _ = fs::remove_dir_all(&uni_edge);

        let fm1 = parse_adr_frontmatter(
            "---\n  indented_before: 1\nstatus: accepted\ntripwires:\n  orphan: 1\n  - kind: x\n---\n",
        );
        assert!(fm1.contains_key("tripwires"));
        let fm2 = parse_adr_frontmatter("---\nstatus: accepted\n---\n");
        assert!(fm2.contains_key("status"));
        let ym = parse_yaml_mapping(&[
            (0, String::from("a:")),
            (2, String::from("- 1")),
            (0, String::from("b: 2")),
        ]);
        assert!(ym.contains_key("a"));

        let doc_nottbl =
            parse_toml("[core.coverage]\nscalar = 1\n[core.coverage.a]\npaths = [\"src/**\"]\n")
                .unwrap_or_default();
        assert_eq!(load_coverage_groups(&doc_nottbl).len(), 1);
        assert_eq!(strip_c_comments("/* a\nb */"), "    \n    ");
        write_rel(
            &root,
            THRESHOLDS_REL,
            "[core.coverage.all]\npaths = [\"src/**\"]\nline = 10.0\nbranch = 10.0\n",
        );
        let _ = evaluate_coverage_groups(
            &root,
            &CoverageOptions {
                reports: vec![root.join("ok_cov.lcov")],
                write_back: false,
                check_unrecorded: true,
                only: vec![String::from("src/**")],
                ignore: vec![],
            },
        );
        write_rel(&root, "clean_env.json", r#"{"error":"not found"}"#);
        assert_eq!(
            check_error_envelopes(&[root.join("clean_env.json")])
                .1
                .len(),
            0
        );
        assert_eq!(
            scan_error_envelope(concat!(
                "AKIA",
                "1234567890ABCDEFx ",
                "AKIA",
                "1234567890ABCDEF_"
            )),
            Vec::<&str>::new()
        );
        let _ = check_anti_tautology_paths(
            &[root.join("tests/test_x.py")],
            Some(&root),
            &[],
            Some("HEAD"),
        );
        for ip in [
            "http://192.0.0.1/",
            "http://192.0.2.1/",
            "http://198.18.0.1/",
            "http://198.19.0.1/",
            "http://198.51.100.1/",
            "http://203.0.113.1/",
        ] {
            assert!(ssrf_target_problem(ip, &schemes).is_some());
        }
        assert!(
            VerifyOracleResult {
                oracle: String::from("o.py"),
                passed: false,
                mutation: None,
                detail: String::from("fail"),
            }
            .format_text()
            .contains("red:")
        );
        assert!(is_allowed_skip_reason("#123", &[]));
        assert_eq!(
            check_python_tautologies("s.py", "@skip\ndef test_a():\n    assert 1 == 2\n", &[])
                .len(),
            1
        );
        assert_eq!(
            check_brace_tautologies(
                "pa.rs",
                "pub async fn test_pa() { assert_eq!(a, b); }\n",
                &[],
            )
            .len(),
            0
        );
        assert_eq!(parse_yaml_scalar("'sq'").as_str(), Some("sq"));
        let denied_recs = vec![
            JsonValue::Object(vec![(
                String::from("decision"),
                JsonValue::Str(String::from("denied")),
            )]),
            JsonValue::Object(vec![
                (String::from("key"), JsonValue::Str(String::from("g1"))),
                (
                    String::from("seconds"),
                    JsonValue::Float(String::from("1.0")),
                ),
            ]),
        ];
        assert!(compute_telemetry_metric(&denied_recs, "guard_denial_rate", None, None).is_some());
        let ok_tw = eval_tripwire_entry(
            "a.md",
            &YamlVal::Map(BTreeMap::from([
                (
                    String::from("kind"),
                    YamlVal::Str(String::from("telemetry")),
                ),
                (
                    String::from("metric"),
                    YamlVal::Str(String::from("gate_duration_seconds")),
                ),
                (String::from("gate"), YamlVal::Str(String::from("g1"))),
                (String::from("op"), YamlVal::Str(String::from(">"))),
                (String::from("threshold"), YamlVal::Num(999.0)),
            ])),
            &denied_recs,
            &root,
            false,
        );
        assert_eq!(ok_tw.status, "ok");
        assert!(
            !run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 2.0,
                    extension: String::from(".txt"),
                    command: vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("kill -9 $$"),
                        String::from("_"),
                        String::from("{file}"),
                    ],
                }
            )
            .ok
        );

        assert!(
            run_parser_fuzz(
                &root,
                &ParserFuzzOptions {
                    mode: ParserFuzzMode::Parser,
                    timeout_secs: 2.0,
                    extension: String::from(".txt"),
                    command: vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("exit 0"),
                        String::from("_"),
                        String::from("{file}"),
                    ],
                }
            )
            .ok
        );

        assert!(render_tripwire_evaluations_text(&[]).contains("adr-tripwires: green"));

        assert!(git_raw_output(Path::new("/nonexistent/ratchet/cwd"), &["status"]).is_none());
        assert_eq!(markdown_bullets("no dash\n- a: b\n").len(), 1);
        for bad_cond in ["no paren", "(unclosed", "(noslash)", "(bad/2)", "(1/bad)"] {
            assert!(parse_condition_coverage(bad_cond).is_none());
        }
        let mut t4 = BTreeMap::new();
        assert!(parse_cobertura_xml("<broken", &root, &mut t4).is_err());
        for bad_rng in ["a:nodash", "a:bad-2", "a:1-bad"] {
            assert!(parse_range_suffix(bad_rng).is_none());
        }
        write_rel(&root, "bad_w_val.json", r#"{"a":"bad"}"#);
        assert!(load_mutation_weights(&root.join("bad_w_val.json")).is_ok());
        assert!(parse_pos_pair(None).is_none());
        assert!(parse_pos_pair(Some(&JsonValue::Bool(true))).is_none());
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::Bool(true),
                JsonValue::I64(1),
            ])))
            .is_none()
        );
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::I64(-1),
                JsonValue::I64(1),
            ])))
            .is_none()
        );
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::I64(1),
                JsonValue::Bool(true),
            ])))
            .is_none()
        );
        assert!(
            parse_pos_pair(Some(&JsonValue::Array(vec![
                JsonValue::I64(1),
                JsonValue::I64(-1),
            ])))
            .is_none()
        );
        write_rel(&root, THRESHOLDS_REL, "bad = [");
        assert!(read_recorded_test_floor(&root).is_none());
        for bad_sv in ["1", "1.2", "a.2.3", "1.b.3", "1.2.c"] {
            assert!(parse_semver(bad_sv).is_none());
        }
        for bad_ip in [
            "0xzz",
            "0777777777777777777777777",
            "9999999999999999999999999",
        ] {
            assert!(parse_numeric_ip(bad_ip).is_none());
        }
        assert!(parse_budget_spec("a=notnum").is_none());
        let _ = check_brace_tautologies("nb.ts", "test('nobrace')", &[]);
        let _ = check_brace_tautologies(
            "edge.ts",
            "test(123)\ntest('unclosed\n#[test]\nfn t() { assert_eq!(a, b }\n",
            &[],
        );
        let non_str_lock = JsonValue::Object(vec![
            (String::from("paths"), JsonValue::Array(vec![])),
            (
                String::from("digests"),
                JsonValue::Object(vec![(String::from("a"), JsonValue::I64(1))]),
            ),
        ]);
        assert_eq!(check_holdout_digests(&root, &non_str_lock).0.len(), 0);
        assert!(
            send_http_probe(
                &LoadTarget {
                    method: String::from("GET"),
                    url: String::from("http://127.0.0.1:bad/"),
                    expected_status: None,
                    body: None,
                },
                Duration::from_millis(50)
            )
            .is_err()
        );
        let lt_any = parse_load_target("http://127.0.0.1:80/a");
        assert!(lt_any.is_ok_and(|t| t.accepts(200)));
        assert!(
            ParserFuzzReport {
                ok: true,
                cases_run: 5,
                problems: vec![],
            }
            .format_text()
            .contains("parser-fuzz: green")
        );

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn load_smoke_until_stopped_and_probe_errors() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("load-smoke-until-stopped");
        let target_body = LoadTarget {
            method: String::from("POST"),
            url: String::from("http://127.0.0.1:9/auth"),
            expected_status: Some(422),
            body: Some(b"{}".to_vec()),
        };
        assert_eq!(
            target_body.announcement_line(),
            "POST http://127.0.0.1:9/auth 422 {}"
        );
        assert_eq!(
            LoadTarget {
                method: String::from("GET"),
                url: String::from("http://127.0.0.1:9/h"),
                expected_status: None,
                body: None,
            }
            .announcement_line(),
            "GET http://127.0.0.1:9/h"
        );
        assert!(matches!(
            classify_io_error(
                "c",
                &std::io::Error::from(std::io::ErrorKind::ConnectionRefused)
            ),
            ProbeError::Refused(_)
        ));
        assert!(matches!(
            classify_io_error(
                "r",
                &std::io::Error::from(std::io::ErrorKind::ConnectionReset)
            ),
            ProbeError::ConnectionLost(_)
        ));
        assert!(matches!(
            classify_io_error("r", &std::io::Error::from(std::io::ErrorKind::TimedOut)),
            ProbeError::Other(_)
        ));

        // Nonexistent parent dir fails announcement cleanly
        assert!(
            announce_and_wait_hold(
                &UntilStoppedConfig {
                    stopping: root.join("missing/dir/stopping"),
                    sending: root.join("missing/dir/sending"),
                    hold_within_secs: 0.1,
                },
                std::slice::from_ref(&target_body),
            )
            .is_err()
        );

        // Gate never releases -> timeout failure
        let no_release = run_load_smoke(&LoadSmokeOptions {
            targets: vec![target_body.clone()],
            concurrency: 1,
            requests: Some(1),
            seconds: 0.1,
            min_requests: 0,
            timeout_secs: 0.1,
            until_stopped: Some(UntilStoppedConfig {
                stopping: root.join("never.stopping"),
                sending: root.join("never.sending"),
                hold_within_secs: 0.03,
            }),
        });
        assert!(!no_release.ok);
        assert!(no_release.problems[0].contains("did not release"));

        // Post-stopping refused connection exits cleanly
        let closed = TcpListener::bind("127.0.0.1:0")?;
        let closed_addr = closed.local_addr()?;
        drop(closed);
        let stopping_ref = root.join("ref.stopping");
        let sending_ref = root.join("ref.sending");
        fs::write(&stopping_ref, "stopping\n")?;
        let ref_ok = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{closed_addr}/h"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 1.0,
            min_requests: 0,
            timeout_secs: 0.2,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_ref,
                sending: sending_ref,
                hold_within_secs: 0.2,
            }),
        });
        assert!(ref_ok.ok, "{:?}", ref_ok.problems);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn load_smoke_until_stopped_cutoffs_and_timeout() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("load-smoke-until-stopped-cutoffs");

        // Post-stopping late connection closed cleanly -> excused; early close -> error
        let drop_l = TcpListener::bind("127.0.0.1:0")?;
        let drop_addr = drop_l.local_addr()?;
        let stopping_late = root.join("late.stopping");
        let stopping_early = root.join("early.stopping");
        let stopping_early_srv = stopping_early.clone();
        let drop_srv = thread::spawn(move || {
            for (i, mut stream) in drop_l.incoming().take(2).flatten().enumerate() {
                let mut buf = [0u8; 256];
                let _ = stream.read(&mut buf);
                if i == 1 {
                    let _ = fs::write(&stopping_early_srv, "stopping\n");
                    thread::sleep(Duration::from_millis(20));
                }
                drop(stream);
            }
        });
        fs::write(&stopping_late, "stopping\n")?;
        let late_res = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{drop_addr}/h"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 1.0,
            min_requests: 0,
            timeout_secs: 0.5,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_late,
                sending: root.join("late.sending"),
                hold_within_secs: 0.2,
            }),
        });
        assert!(late_res.ok, "{:?}", late_res.problems);

        let sending_early = root.join("early.sending");
        fs::write(holding_marker_path(&sending_early), "held")?;
        let early_res = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{drop_addr}/h"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 1.0,
            min_requests: 0,
            timeout_secs: 0.5,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_early,
                sending: sending_early,
                hold_within_secs: 0.2,
            }),
        });
        let _ = drop_srv.join();
        assert!(!early_res.ok);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn load_smoke_until_stopped_timeout_and_ok() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("load-smoke-until-stopped-timeout");

        // Read timeout (non-connection-lost error) + clean exit when stopping appears after OK
        let slow_l = TcpListener::bind("127.0.0.1:0")?;
        let slow_addr = slow_l.local_addr()?;
        let stopping_ok = root.join("ok.stopping");
        let stopping_ok_srv = stopping_ok.clone();
        let slow_srv = thread::spawn(move || {
            for (i, mut stream) in slow_l.incoming().take(2).flatten().enumerate() {
                let mut b = [0u8; 256];
                let _ = stream.read(&mut b);
                if i == 0 {
                    thread::sleep(Duration::from_millis(120));
                } else {
                    let _ = fs::write(&stopping_ok_srv, "stopping\n");
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                }
            }
        });
        let timeout_res = send_http_probe(
            &LoadTarget {
                method: String::from("GET"),
                url: format!("http://{slow_addr}/slow"),
                expected_status: Some(200),
                body: None,
            },
            Duration::from_millis(40),
        );
        assert!(matches!(timeout_res, Err(ProbeError::Other(_))));

        let sending_ok = root.join("ok.sending");
        fs::write(holding_marker_path(&sending_ok), "held")?;
        let ok_res = run_load_smoke(&LoadSmokeOptions {
            targets: vec![LoadTarget {
                method: String::from("GET"),
                url: format!("http://{slow_addr}/ok"),
                expected_status: Some(200),
                body: None,
            }],
            concurrency: 1,
            requests: None,
            seconds: 2.0,
            min_requests: 1,
            timeout_secs: 1.0,
            until_stopped: Some(UntilStoppedConfig {
                stopping: stopping_ok,
                sending: sending_ok,
                hold_within_secs: 0.2,
            }),
        });
        let _ = slow_srv.join();
        assert!(ok_res.ok, "{:?}", ok_res.problems);

        let univ = UniverseReport {
            ok: true,
            exit_code: 0,
            fatal_error: None,
            product_files: 1,
            accounted: vec![(String::from("src/a.rs"), String::from("core"))],
            excluded: vec![(
                String::from("gen/x.rs"),
                String::from("generated"),
                String::from("binding"),
            )],
            unaccounted: Vec::new(),
            errors: Vec::new(),
        };
        let univ_json = univ.to_json();
        assert!(univ_json.contains("\"group\":\"core\""));
        assert!(univ_json.contains("\"reason\":\"generated\""));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn r4_cone_changed_tests_isolates_unrelated_crates_and_batches_cargo() {
        let ws_dir = temp_dir("r4-cone");
        init_git(&ws_dir);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/a\", \"crates/b\", \"crates/unrelated\"]\n",
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/b/Cargo.toml",
                "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\npkg-a = { path = \"../a\" }\n",
            ),
            (
                "crates/unrelated/Cargo.toml",
                "[package]\nname = \"pkg-unrelated\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/a/src/mod.rs", "pub fn fa() -> i32 { 1 }\n"),
            (
                "crates/a/src/mod_tests.rs",
                "#[test]\nfn ta() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/a/tests/int_a.rs",
                "mod support;\n#[test]\nfn ia() { assert_eq!(1, 1); }\n",
            ),
            ("crates/a/tests/support/helper.rs", "pub fn h() {}\n"),
            (
                "crates/b/tests/integration/main.rs",
                "#[test]\nfn ib() { assert_eq!(1, 1); }\n",
            ),
            ("crates/b/tests/integration/sub.rs", "pub fn s() {}\n"),
            (
                "crates/unrelated/src/models_tests.rs",
                "#[test]\nfn tu() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/unrelated/tests/modern.rs",
                "#[test]\nfn iu() { assert_eq!(1, 1); }\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "ws-init"]);

        write_rel(&ws_dir, "crates/a/src/mod.rs", "pub fn fa() -> i32 { 2 }\n");
        let all_files = git_seen_files(&ws_dir);
        let mapped =
            map_changed_files_to_tests(&ws_dir, &[String::from("crates/a/src/mod.rs")], &all_files);
        assert!(mapped.contains(&String::from("crates/a/src/mod_tests.rs")));
        assert!(mapped.contains(&String::from("crates/a/tests/int_a.rs")));
        assert!(mapped.contains(&String::from("crates/b/tests/integration/main.rs")));
        assert!(
            !mapped.iter().any(|p| p.contains("unrelated")),
            "{mapped:?}"
        );
        assert!(
            !mapped
                .iter()
                .any(|p| p.ends_with("sub.rs") || p.ends_with("helper.rs"))
        );

        let sub_mapped = map_changed_files_to_tests(
            &ws_dir,
            &[
                String::from("crates/b/tests/integration/sub.rs"),
                String::from("crates/a/tests/support/helper.rs"),
            ],
            &all_files,
        );
        assert!(sub_mapped.contains(&String::from("crates/b/tests/integration/main.rs")));
        assert!(sub_mapped.contains(&String::from("crates/a/tests/int_a.rs")));

        let ws_graph = WorkspaceGraph::discover_from_files(&ws_dir, &all_files);
        let batched = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("nextest"),
                String::from("run"),
            ],
            &[
                String::from("crates/a/src/mod_tests.rs"),
                String::from("crates/b/tests/integration/main.rs"),
            ],
            &ws_graph,
        );
        assert!(batched.is_some_and(
            |a| a.contains(&String::from("pkg-a")) && a.contains(&String::from("pkg-b"))
        ));
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_includes_src_only_reverse_dependents_and_handles_bin_crates() {
        let ws_dir = temp_dir("r4-cone-src-bin");
        git_run(&ws_dir, &["init", "-b", "main"]);
        git_run(&ws_dir, &["config", "user.email", "t@example.com"]);
        git_run(&ws_dir, &["config", "user.name", "Test"]);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"crates/guards\", \"crates/cli\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/guards/Cargo.toml",
                "[package]\nname = \"demo-guards\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/cli/Cargo.toml",
                "[package]\nname = \"demo-cli\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            ("crates/core/src/lib.rs", "pub fn val() -> i32 { 1 }\n"),
            (
                "crates/guards/src/lib.rs",
                "pub fn check() -> i32 { demo_core::val() }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok() { assert_eq!(1, 1); }\n}\n",
            ),
            (
                "crates/cli/src/main.rs",
                "fn main() { let _ = demo_core::val(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_cli() { assert_eq!(1, 1); }\n}\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        let all_files = git_seen_files(&ws_dir);
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[String::from("crates/core/src/lib.rs")],
            &all_files,
        );
        assert!(
            mapped.contains(&String::from("crates/guards/src/lib.rs")),
            "{mapped:?}"
        );
        assert!(
            mapped.contains(&String::from("crates/cli/src/main.rs")),
            "{mapped:?}"
        );

        let ws_graph = WorkspaceGraph::discover_from_files(&ws_dir, &all_files);
        let lib_args = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("test"),
                String::from("--workspace"),
            ],
            &[String::from("crates/guards/src/lib.rs")],
            &ws_graph,
        );
        assert_eq!(
            lib_args,
            Some(vec![
                String::from("cargo"),
                String::from("test"),
                String::from("-p"),
                String::from("demo-guards"),
                String::from("--lib"),
            ])
        );

        let bin_args = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("test"),
                String::from("--workspace"),
                String::from("--"),
                String::from("--"),
                String::from("--nocapture"),
            ],
            &[String::from("crates/cli/src/main.rs")],
            &ws_graph,
        );
        assert_eq!(
            bin_args,
            Some(vec![
                String::from("cargo"),
                String::from("test"),
                String::from("-p"),
                String::from("demo-cli"),
                String::from("--"),
                String::from("--nocapture"),
            ])
        );
        assert_eq!(pkg_src_prefix("."), "src");
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_sidecar_submod_and_deleted_ls_files() {
        let ws_dir = temp_dir("r4-cone-sidecar");
        init_git(&ws_dir);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"crates/sidecar\", \"crates/submod\", \"crates/tool\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/sidecar/Cargo.toml",
                "[package]\nname = \"demo-sidecar\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/submod/Cargo.toml",
                "[package]\nname = \"demo-submod\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/tool/Cargo.toml",
                "[package]\nname = \"demo-tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            ("crates/core/src/lib.rs", "pub fn val() -> i32 { 1 }\n"),
            (
                "crates/sidecar/src/lib.rs",
                "pub fn s() -> i32 { demo_core::val() }\n",
            ),
            (
                "crates/sidecar/src/extra_tests.rs",
                "#[test]\nfn ok_sidecar() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/submod/src/lib.rs",
                "mod inner;\npub fn m() -> i32 { demo_core::val() }\n",
            ),
            ("crates/submod/src/notes.txt", "doc\n"),
            (
                "crates/submod/src/inner.rs",
                "#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_sub() { assert_eq!(1, 1); }\n}\n",
            ),
            (
                "crates/tool/src/bin/run.rs",
                "fn main() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_bin() { assert_eq!(1, 1); }\n}\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        write_rel(
            &ws_dir,
            "crates/core/src/lib.rs",
            "pub fn val() -> i32 { 2 }\n",
        );
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "bump"]);

        let (committed_changed, all_files) = git_changed_and_seen_files(&ws_dir, "HEAD~1");
        assert!(committed_changed.contains(&String::from("crates/core/src/lib.rs")));
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[String::from("crates/core/src/lib.rs")],
            &all_files,
        );
        assert!(mapped.contains(&String::from("crates/sidecar/src/lib.rs")));
        assert!(mapped.contains(&String::from("crates/submod/src/lib.rs")));
        assert!(mapped.contains(&String::from("crates/tool/src/bin/run.rs")));

        write_rel(&ws_dir, "untracked.txt", "u\n");
        let _ = fs::remove_file(ws_dir.join("crates/sidecar/src/extra_tests.rs"));
        let after_del = git_seen_files(&ws_dir);
        assert!(after_del.contains(&String::from("untracked.txt")));
        assert!(!after_del.contains(&String::from("crates/sidecar/src/extra_tests.rs")));
        assert_eq!(
            parse_git_status_porcelain_z("M  a.rs\0R  b.rs\0old.rs\0"),
            vec!["a.rs", "b.rs"]
        );
        let no_git = temp_dir("r4-no-git-changed");
        assert_eq!(git_changed_files(&no_git, "HEAD"), Vec::<String>::new());
        let _ = fs::remove_dir_all(&no_git);
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_emits_both_integ_and_src_unit_tests_and_bin_entry() {
        let ws_dir = temp_dir("r4-cone-both-and-bin");
        init_git(&ws_dir);
        for (rel, body) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"crates/both\", \"crates/libbin\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            (
                "crates/both/Cargo.toml",
                "[package]\nname = \"demo-both\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            (
                "crates/libbin/Cargo.toml",
                "[package]\nname = \"demo-libbin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
            ),
            ("crates/core/src/lib.rs", "pub fn val() -> i32 { 1 }\n"),
            (
                "crates/both/src/lib.rs",
                "pub fn b() -> i32 { demo_core::val() }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_unit() { assert_eq!(1, 1); }\n}\n",
            ),
            (
                "crates/both/tests/cli.rs",
                "#[test]\nfn ok_integ() { assert_eq!(1, 1); }\n",
            ),
            (
                "crates/libbin/src/lib.rs",
                "pub fn helper() -> i32 { demo_core::val() }\n",
            ),
            (
                "crates/libbin/src/bin/tool.rs",
                "fn main() { let _ = demo_libbin::helper(); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok_tool() { assert_eq!(1, 1); }\n}\n",
            ),
        ] {
            write_rel(&ws_dir, rel, body);
        }
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        let all_files = git_seen_files(&ws_dir);
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[String::from("crates/core/src/lib.rs")],
            &all_files,
        );
        assert!(
            mapped.contains(&String::from("crates/both/tests/cli.rs")),
            "{mapped:?}"
        );
        assert!(
            mapped.contains(&String::from("crates/both/src/lib.rs")),
            "{mapped:?}"
        );
        assert!(
            mapped.contains(&String::from("crates/libbin/src/bin/tool.rs")),
            "{mapped:?}"
        );
        assert!(
            !mapped.contains(&String::from("crates/libbin/src/lib.rs")),
            "{mapped:?}"
        );

        let ws_graph = WorkspaceGraph::discover_from_files(&ws_dir, &all_files);
        let tool_args = build_batched_cargo_test_args(
            &ws_dir,
            &[
                String::from("cargo"),
                String::from("test"),
                String::from("--workspace"),
            ],
            &[String::from("crates/libbin/src/bin/tool.rs")],
            &ws_graph,
        );
        assert_eq!(
            tool_args,
            Some(vec![
                String::from("cargo"),
                String::from("test"),
                String::from("-p"),
                String::from("demo-libbin"),
            ])
        );
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_wire_compat_draft_additive_openapi_and_absolute_cov_lines() {
        let ws_dir = temp_dir("r4-wire-cov");
        write_rel(
            &ws_dir,
            "oa_base.json",
            r##"{"openapi":"3.1.0","info":{"version":"1.0.0-draft"},"paths":{"/items":{"get":{"parameters":[{"$ref":"#/components/parameters/P"},{"name":"q","in":"query","required":false,"schema":{"type":"string"}}],"responses":{"200":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ItemResp"}}}},"400":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/"}}}}}}}},"components":{"schemas":{"ItemResp":{"type":"object","required":["id"],"properties":{"id":{"type":"string"},"extra":{"type":"integer"}}}}}}"##,
        );
        write_rel(
            &ws_dir,
            "oa_head.json",
            r##"{"openapi":"3.1.0","info":{"version":"1.0.0-draft"},"paths":{"/items":{"get":{"parameters":[{"$ref":"#/components/parameters/P"},{"name":"q","in":"query","required":false,"schema":{"type":"string"}}],"responses":{"200":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ItemResp"}}}},"400":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/"}}}}}}},"/orders":{"post":{"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/NewOrder"}}}},"responses":{"201":{}}}}},"components":{"schemas":{"ItemResp":{"type":"object","required":["id","extra"],"properties":{"id":{"type":"string"},"extra":{"type":"integer"}}},"NewOrder":{"type":"object","required":["sku"],"properties":{"sku":{"type":"string"}}}}}}"##,
        );
        assert_eq!(
            check_wire_compat(
                &ws_dir.join("oa_base.json"),
                &ws_dir.join("oa_head.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("deployed")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        write_rel(
            &ws_dir,
            "ratchet.toml",
            "[project]\nname = \"demo\"\nschema_version = 1\nlifecycle = \"draft\"\n",
        );
        write_rel(
            &ws_dir,
            "oa_break.json",
            r#"{"openapi":"3.1.0","info":{"version":"1.0.0-draft"},"paths":{}}"#,
        );
        assert_eq!(
            check_wire_compat(
                &ws_dir.join("oa_base.json"),
                &ws_dir.join("oa_break.json"),
                &WireCompatOptions {
                    root: Some(ws_dir.clone()),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &ws_dir.join("oa_base.json"),
                &ws_dir.join("oa_break.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("deployed")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );

        write_rel(&ws_dir, "crates/a/src/mod.rs", "pub fn fa() -> i32 { 1 }\n");
        write_rel(
            &ws_dir,
            THRESHOLDS_REL,
            "[rust.coverage.abs]\npaths = [\"crates/a/**\"]\nabsolute = true\n",
        );
        write_rel(
            &ws_dir,
            "abs.lcov",
            "SF:crates/a/src/mod.rs\nDA:1,0\nDA:2,1\nBRDA:1,0,0,0\nBRDA:2,0,0,1\nend_of_record\n",
        );
        let abs_rep = evaluate_coverage_groups(
            &ws_dir,
            &CoverageOptions {
                reports: vec![PathBuf::from("abs.lcov")],
                write_back: false,
                check_unrecorded: false,
                only: vec![],
                ignore: vec![],
            },
        );
        assert!(!abs_rep.ok);
        assert!(
            abs_rep
                .problems
                .iter()
                .any(|p| p.contains("crates/a/src/mod.rs:1:"))
        );
        let mut empty_refs = BTreeSet::new();
        extract_schema_refs_from_type("#/components/schemas/", &mut empty_refs);
        assert_eq!(empty_refs.len(), 0);
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_changed_tests_mutation_plan_and_openapi_edge_paths() {
        let ws_dir = temp_dir("r4-edges");
        init_git(&ws_dir);
        write_rel(
            &ws_dir,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/a\"]\n",
        );
        write_rel(
            &ws_dir,
            "crates/a/Cargo.toml",
            "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_rel(&ws_dir, "root_lib.rs", "pub fn r() -> i32 { 1 }\n");
        write_rel(&ws_dir, "crates/a/src/calc.rs", "pub fn c() -> i32 { 1 }\n");
        write_rel(
            &ws_dir,
            "crates/a/src/calc_tests.rs",
            "#[test]\nfn u() {}\n",
        );
        write_rel(&ws_dir, "crates/a/benches/b.rs", "fn main() {}\n");
        write_rel(
            &ws_dir,
            "crates/a/tests/calc_extra.rs",
            "#[test]\nfn e() {}\n",
        );
        write_rel(&ws_dir, "crates/a/tests/top.rs", "#[test]\nfn t() {}\n");
        write_rel(
            &ws_dir,
            "crates/a/tests/suite/main.rs",
            "#[test]\nfn m() {}\n",
        );
        write_rel(&ws_dir, "crates/a/tests/suite/helper.rs", "pub fn h() {}\n");
        write_rel(&ws_dir, "crates/a/tests/unlinked/sub.rs", "pub fn u() {}\n");
        write_rel(&ws_dir, "tests/readme.txt", "note\n");
        write_rel(
            &ws_dir,
            BINDING_REL,
            "## Tests\n| Suite | Gate | Test files | Run files |\n| --- | --- | --- | --- |\n| unit | `just u` | `crates/a/src/*_tests.rs` | `cargo test --help` |\n| orphan | `just o` | `root_*.rs` | `cargo test --help` |\n",
        );
        git_run(&ws_dir, &["add", "."]);
        git_run(&ws_dir, &["commit", "-m", "init"]);

        write_rel(&ws_dir, "crates/a/src/calc.rs", "pub fn c() -> i32 { 2 }\n");
        write_rel(
            &ws_dir,
            "crates/a/tests/suite/helper.rs",
            "pub fn h() { let _ = 1; }\n",
        );
        write_rel(&ws_dir, "tests/readme.txt", "note2\n");
        write_rel(&ws_dir, "root_lib.rs", "pub fn r() -> i32 { 2 }\n");

        let all = git_seen_files(&ws_dir);
        let mapped = map_changed_files_to_tests(
            &ws_dir,
            &[
                String::from("root_lib.rs"),
                String::from("crates/a/src/calc.rs"),
                String::from("crates/a/benches/b.rs"),
                String::from("crates/a/Cargo.toml"),
                String::from("crates/a/tests/top.rs"),
                String::from("crates/a/tests/suite/main.rs"),
                String::from("crates/a/tests/unlinked/sub.rs"),
            ],
            &all,
        );
        assert!(mapped.contains(&String::from("crates/a/tests/calc_extra.rs")));
        assert!(mapped.contains(&String::from("crates/a/tests/top.rs")));
        assert!(mapped.contains(&String::from("crates/a/tests/suite/main.rs")));

        let exec_rep = run_changed_tests(
            &ws_dir,
            &ChangedTestsOptions {
                base: Some(String::from("HEAD")),
                suites: vec![String::from("all")],
                include_tier1: true,
                list_only: false,
                check_coverage: false,
                max_unmapped: None,
            },
        );
        assert!(exec_rep.ok, "{:?}", exec_rep.messages);

        let plan_hunk_scoped = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                base: Some(String::from("HEAD")),
                hunk_scoped: true,
                include_paired_tests: true,
                shard_index: 1,
                shard_total: 2,
                min_per_shard: 1,
                format: MutationPlanFormat::Lines,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_hunk_scoped.contains("crates/a/src/calc.rs:1-1"));

        let plan_active = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                items: vec![String::from("crates/a/src/calc.rs:1-1")],
                shard_index: 1,
                shard_total: 4,
                min_per_shard: 5,
                format: MutationPlanFormat::Json,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_active.contains("\"pkg-a\""));
        let plan_idle_json = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                items: vec![String::from("crates/a/src/calc.rs:1-1")],
                shard_index: 4,
                shard_total: 4,
                min_per_shard: 5,
                format: MutationPlanFormat::Json,
                ..MutationPlanOptions::default()
            },
        );
        assert!(plan_idle_json.contains("\"idle\":true"));
        let plan_idle_lines = run_mutation_plan(
            &ws_dir,
            &MutationPlanOptions {
                items: vec![String::from("crates/a/src/calc.rs:1-1")],
                shard_index: 4,
                shard_total: 4,
                min_per_shard: 5,
                format: MutationPlanFormat::Lines,
                ..MutationPlanOptions::default()
            },
        );
        assert_eq!(plan_idle_lines, "");
        let _ = fs::remove_dir_all(&ws_dir);
    }

    #[test]
    fn r4_openapi_transitive_ref_and_flat_field_edges() {
        let ws_dir = temp_dir("r4-oa-edges");
        write_rel(
            &ws_dir,
            "oa1.json",
            r##"{"info":{"version":"1.0.0"},"paths":{"/bad":"str","/x":{"summary":"x","delete":{},"post":{"parameters":[{"name":"p"}],"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ReqA"}}}},"responses":{"204":{},"200":{"content":{"application/json":{"schema":{"type":"array","items":{"type":"integer","format":"int64"}}}}}}}}},"components":{"schemas":{"Token":{"type":"string"},"ReqA":{"type":"object","properties":{"addr":{"$ref":"#/components/schemas/Addr"}}},"Addr":{"type":"object","properties":{"zip":{"type":"string"}}}}}}"##,
        );
        write_rel(
            &ws_dir,
            "oa2.json",
            r##"{"info":{"version":"1.1.0"},"paths":{"/x":{"post":{"parameters":[{"name":"p"}],"requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/ReqA"}}}},"responses":{"204":{},"200":{"content":{"application/json":{"schema":{"type":"array","items":{"type":"integer","format":"int64"}}}}}}}}},"components":{"schemas":{"ReqA":{"type":"object","properties":{"addr":{"$ref":"#/components/schemas/Addr"}}},"Addr":{"type":"object","required":["street"],"properties":{"zip":{"type":"string"},"street":{"type":"string"}}}}}}"##,
        );
        assert_ne!(
            check_wire_compat(
                &ws_dir.join("oa1.json"),
                &ws_dir.join("oa2.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("active")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        assert_ne!(
            check_wire_compat(
                &ws_dir.join("oa1.json"),
                &ws_dir.join("oa2.json"),
                &WireCompatOptions {
                    lifecycle: Some(String::from("invalid-lc")),
                    ..WireCompatOptions::default()
                }
            ),
            Vec::<String>::new()
        );
        write_rel(
            &ws_dir,
            "flat1.json",
            r#"{"version":"1.0.0","fields":{"op:GET /a":{"type":"operation","required":true}}}"#,
        );
        write_rel(
            &ws_dir,
            "flat2.json",
            r#"{"version":"1.1.0","fields":{"op:GET /a":{"type":"operation","required":true},"op:POST /b":{"type":"operation","required":true},"schema:Resp.id":{"type":"string","required":true}}}"#,
        );
        assert_eq!(
            check_wire_compat(
                &ws_dir.join("flat1.json"),
                &ws_dir.join("flat2.json"),
                &WireCompatOptions::default()
            ),
            Vec::<String>::new()
        );
        let _ = fs::remove_dir_all(&ws_dir);
    }
}
