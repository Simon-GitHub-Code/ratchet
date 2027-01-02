mod handlers;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::json::JsonValue;
use ratchet_core::quality_ops::amplification_eval::{
    EvalFalsifyOptions, QueryAmplificationOptions, evaluate_eval_falsify,
    evaluate_query_amplification,
};
use ratchet_core::quality_ops::boundary_checks::{
    CleanRoomOracleOptions, CrateDisjointOptions, KernelAnchorsOptions, RustPurityOptions,
    evaluate_clean_room_oracle, evaluate_crate_disjoint, evaluate_kernel_anchors,
    evaluate_rust_purity,
};
use ratchet_core::quality_ops::hazards::{HazardsOptions, evaluate_hazards};
use ratchet_core::quality_ops::rustdoc_checks::{
    ReachabilityOptions, RustEncapsulationOptions, evaluate_reachability,
    evaluate_rust_encapsulation,
};
use ratchet_core::quality_ops::{
    DiffClonesOptions, DiffCoverageOptions, HotspotOptions, MetricsCeilingsOverride,
    MetricsOptions, MutateHunksOptions, ParserFuzzMode, ParserFuzzOptions, evaluate_code_metrics,
    evaluate_diff_clones, evaluate_diff_coverage, evaluate_hotspot_complexity, parse_shard_spec,
    parser_fuzz_corpus, plan_or_run_mutate_hunks, run_parser_fuzz,
};

pub(super) struct ArgCursor<'a> {
    args: &'a [&'a str],
    idx: usize,
    sub: &'a str,
}

impl<'a> ArgCursor<'a> {
    pub(super) const fn new(args: &'a [&'a str], sub: &'a str) -> Self {
        Self { args, idx: 0, sub }
    }

    pub(super) fn next(&mut self) -> Option<&'a str> {
        let val = self.args.get(self.idx).copied()?;
        self.idx += 1;
        Some(val)
    }

    pub(super) fn val(&mut self, flag: &str) -> Result<&'a str, String> {
        match self.next() {
            Some(v) => Ok(v),
            None => Err(format!(
                "ratchet quality {}: {flag} requires a value",
                self.sub
            )),
        }
    }

    pub(super) fn parse_val<T: std::str::FromStr>(&mut self, flag: &str) -> Result<T, String> {
        let raw = self.val(flag)?;
        match raw.parse::<T>() {
            Ok(v) => Ok(v),
            Err(_) => Err(format!(
                "ratchet quality {}: invalid {flag} '{raw}'",
                self.sub
            )),
        }
    }

    pub(super) fn parse_pos_usize(&mut self, flag: &str) -> Result<usize, String> {
        let n = self.parse_val::<usize>(flag)?;
        if n > 0 {
            Ok(n)
        } else {
            Err(format!("{flag} must be positive"))
        }
    }

    pub(super) fn parse_pos_f64(&mut self, flag: &str) -> Result<f64, String> {
        let f = self.parse_val::<f64>(flag)?;
        if f.is_finite() && f > 0.0 {
            Ok(f)
        } else {
            Err(format!("{flag} must be positive"))
        }
    }

    pub(super) fn multi_until_flag(&mut self, stops: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(&tok) = self.args.get(self.idx) {
            if stops.is_empty() && tok.starts_with("--") || stops.contains(&tok) {
                break;
            }
            out.push(tok.to_owned());
            self.idx += 1;
        }
        out
    }

    pub(super) fn unexpected(&self, other: &str) -> String {
        format!(
            "ratchet quality {}: unexpected argument '{other}'",
            self.sub
        )
    }
}

pub(super) fn resolve_root(cwd: &Path, override_root: Option<&str>) -> PathBuf {
    override_root.map_or_else(
        || cwd.to_path_buf(),
        |r| {
            let p = PathBuf::from(r);
            if p.is_absolute() { p } else { cwd.join(p) }
        },
    )
}

pub(super) fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { cwd.join(p) }
}

pub(super) fn usage_err(stderr: &mut dyn Write, msg: &str) -> ExitCode {
    let _ = writeln!(stderr, "{msg}");
    ExitCode::Usage
}

pub(super) fn emit_result(
    ok: bool,
    text: &str,
    json: &str,
    json_mode: bool,
    err_to_stderr: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if json_mode {
        let _ = writeln!(stdout, "{json}");
    } else if !ok && err_to_stderr {
        let _ = write!(stderr, "{text}");
    } else {
        let _ = write!(stdout, "{text}");
    }
    if ok { ExitCode::Ok } else { ExitCode::Error }
}

fn run_parser_fuzz_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let split = args.iter().position(|&a| a == "--").unwrap_or(args.len());
    let mut cur = ArgCursor::new(&args[..split], "parser-fuzz");
    let (mut mode, mut timeout, mut ext, mut list_corpus, mut json) = (
        ParserFuzzMode::Parser,
        5.0f64,
        String::from(".txt"),
        false,
        false,
    );
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--mode" => cur.val("--mode").and_then(|v| {
                mode = match v {
                    "parser" => ParserFuzzMode::Parser,
                    "lister" => ParserFuzzMode::Lister,
                    _ => return Err(format!("ratchet quality parser-fuzz: invalid --mode '{v}'")),
                };
                Ok(())
            }),
            "--timeout" => cur.parse_pos_f64("--timeout").map(|f| timeout = f),
            "--extension" => cur.val("--extension").map(|v| v.clone_into(&mut ext)),
            "--list-corpus" => {
                list_corpus = true;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(m) = res {
            return usage_err(stderr, &m);
        }
    }
    if list_corpus {
        let corpus = parser_fuzz_corpus();
        let mut text = String::new();
        for (n, b) in &corpus {
            let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{n}\t{}\n", b.len()));
        }
        let json_s = JsonValue::Array(
            corpus
                .iter()
                .map(|(n, b)| {
                    JsonValue::Object(vec![
                        (String::from("name"), JsonValue::Str((*n).to_owned())),
                        (String::from("bytes"), JsonValue::U64(b.len() as u64)),
                    ])
                })
                .collect(),
        )
        .to_json();
        return emit_result(true, &text, &json_s, json, false, stdout, stderr);
    }
    let command: Vec<String> = args
        .get(split + 1..)
        .unwrap_or(&[])
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if command.is_empty() {
        return usage_err(
            stderr,
            "ratchet quality parser-fuzz: a command to run must follow '--'",
        );
    }
    let rep = run_parser_fuzz(
        cwd,
        &ParserFuzzOptions {
            mode,
            timeout_secs: timeout,
            extension: ext,
            command,
        },
    );
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn infer_metrics_root(cwd: &Path, root_arg: Option<&str>, paths: &[PathBuf]) -> PathBuf {
    if let Some(r) = root_arg {
        return resolve_root(cwd, Some(r));
    }
    if paths.len() == 1 && !paths[0].starts_with(cwd) && paths[0].is_dir() {
        let mut anc = paths[0].as_path();
        while let Some(parent) = anc.parent() {
            if anc.join("ratchet.toml").is_file()
                || anc.join("docs/process/binding.md").is_file()
                || anc.join(".git").exists()
            {
                return anc.to_path_buf();
            }
            anc = parent;
        }
        return paths[0].clone();
    }
    cwd.to_path_buf()
}

fn run_metrics_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "metrics");
    let (mut root_arg, mut include_tests, mut report_only, mut json) = (None, false, false, false);
    let mut raw_paths = Vec::new();
    let mut cli = MetricsCeilingsOverride::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--include-tests" => {
                include_tests = true;
                Ok(())
            }
            "--report-only" => {
                report_only = true;
                Ok(())
            }
            "--max-cognitive" => cur
                .parse_pos_usize("--max-cognitive")
                .map(|v| cli.max_cognitive = Some(v)),
            "--max-cyclomatic" => cur
                .parse_pos_usize("--max-cyclomatic")
                .map(|v| cli.max_cyclomatic = Some(v)),
            "--max-halstead-volume" => cur
                .parse_pos_f64("--max-halstead-volume")
                .map(|v| cli.max_halstead_volume = Some(v)),
            "--max-halstead-difficulty" => cur
                .parse_pos_f64("--max-halstead-difficulty")
                .map(|v| cli.max_halstead_difficulty = Some(v)),
            "--max-halstead-bugs" => cur
                .parse_pos_f64("--max-halstead-bugs")
                .map(|v| cli.max_halstead_bugs = Some(v)),
            "--max-halstead-effort" => cur
                .parse_pos_f64("--max-halstead-effort")
                .map(|v| cli.max_halstead_effort = Some(v)),
            "--max-nesting" => cur
                .parse_pos_usize("--max-nesting")
                .map(|v| cli.max_nesting = Some(v)),
            "--max-params" => cur
                .parse_pos_usize("--max-params")
                .map(|v| cli.max_params = Some(v)),
            "--max-lcom4" => cur
                .parse_pos_usize("--max-lcom4")
                .map(|v| cli.max_lcom4 = Some(v)),
            "--max-fanout" => cur
                .parse_pos_usize("--max-fanout")
                .map(|v| cli.max_fanout = Some(v)),
            "--json" => {
                json = true;
                Ok(())
            }
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            pos => {
                raw_paths.push(pos);
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let base_dir = resolve_root(cwd, root_arg);
    let paths: Vec<PathBuf> = raw_paths
        .into_iter()
        .map(|p| resolve_path(&base_dir, p))
        .collect();
    let root = infer_metrics_root(cwd, root_arg, &paths);
    let rep = evaluate_code_metrics(
        &root,
        &MetricsOptions {
            paths,
            include_tests,
            report_only,
            cli_ceilings: cli,
        },
    );
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_hotspot_complexity_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "hotspot-complexity");
    let mut root_arg = None;
    let mut json = false;
    let mut opts = HotspotOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| opts.base = Some(v.to_owned())),
            "--top" => cur.parse_pos_usize("--top").map(|n| opts.top_n = n),
            "--window" => cur.parse_pos_usize("--window").map(|n| opts.window = n),
            "--min-commits" => cur
                .parse_pos_usize("--min-commits")
                .map(|n| opts.min_commits = n),
            "--min-complexity" => cur
                .parse_pos_usize("--min-complexity")
                .map(|n| opts.min_complexity = n),
            "--json" => {
                json = true;
                Ok(())
            }
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            pos => {
                opts.files.push(pos.to_owned());
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_hotspot_complexity(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_diff_clones_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "diff-clones");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = DiffClonesOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| opts.base = Some(v.to_owned())),
            "--min-tokens" => cur
                .parse_pos_usize("--min-tokens")
                .map(|n| opts.min_tokens = n),
            "--json" => {
                json = true;
                Ok(())
            }
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            pos => {
                opts.paths.push(resolve_path(cwd, pos));
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_diff_clones(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_diff_coverage_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "diff-coverage");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = DiffCoverageOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| opts.base = Some(v.to_owned())),
            "--report" => cur
                .val("--report")
                .map(|v| opts.reports.push(PathBuf::from(v))),
            "--min-pct" => cur.parse_val::<f64>("--min-pct").and_then(|v| {
                if v.is_finite() && (0.0..=100.0).contains(&v) {
                    opts.min_pct = v;
                    Ok(())
                } else {
                    Err(String::from("--min-pct must be in [0.0, 100.0]"))
                }
            }),
            "--files" => {
                let items = cur.multi_until_flag(&[]);
                if items.is_empty() {
                    Err(String::from(
                        "ratchet quality diff-coverage: --files requires a value",
                    ))
                } else {
                    opts.files.extend(items);
                    Ok(())
                }
            }
            "--ignore-rust-try-regions" => {
                opts.ignore_rust_try_regions = true;
                Ok(())
            }
            "--no-branches" => {
                opts.check_branches = false;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            pos => {
                opts.files.push(pos.to_owned());
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_diff_coverage(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_mutate_hunks_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "mutate-hunks");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = MutateHunksOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| opts.base = Some(v.to_owned())),
            "--include-paired-tests" => {
                opts.include_paired_tests = true;
                Ok(())
            }
            "--glob" => cur.val("--glob").map(|v| opts.includes.push(v.to_owned())),
            "--exclude" => cur
                .val("--exclude")
                .map(|v| opts.excludes.push(v.to_owned())),
            "--shard" => cur.val("--shard").and_then(parse_shard_spec).map(|s| {
                opts.shard_index = s.0;
                opts.shard_total = s.1;
            }),
            "--min-per-shard" => cur
                .parse_pos_usize("--min-per-shard")
                .map(|n| opts.min_per_shard = n),
            "--out-diff" => cur
                .val("--out-diff")
                .map(|v| opts.out_diff = Some(PathBuf::from(v))),
            "--out-ranges" => cur
                .val("--out-ranges")
                .map(|v| opts.out_ranges = Some(PathBuf::from(v))),
            "--outcomes" => cur
                .val("--outcomes")
                .map(|v| opts.outcomes_path = Some(PathBuf::from(v))),
            "--mutants-bin" => cur
                .val("--mutants-bin")
                .map(|v| opts.run_mutants_bin = Some(v.to_owned())),
            "--json" => {
                json = true;
                Ok(())
            }
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            pos => {
                opts.items.push(pos.to_owned());
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = plan_or_run_mutate_hunks(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn split_cmd_string(raw: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch.is_ascii_whitespace() => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            Some(_) | None => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err(String::from("unclosed quote in command string"));
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return Err(String::from("command string must not be empty"));
    }
    Ok(parts)
}

fn run_reachability_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "reachability");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = ReachabilityOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--crate" => cur.val("--crate").map(|v| opts.crates.push(v.to_owned())),
            "--entry-crate" => cur
                .val("--entry-crate")
                .map(|v| opts.entry_crates.push(v.to_owned())),
            "--facade" => cur.val("--facade").map(|v| opts.facades.push(v.to_owned())),
            "--allow" => cur.val("--allow").map(|v| opts.allow.push(v.to_owned())),
            "--rustdoc-json" => cur
                .val("--rustdoc-json")
                .map(|v| opts.rustdoc_json_files.push(PathBuf::from(v))),
            "--jobs" => cur.parse_pos_usize("--jobs").map(|j| opts.jobs = Some(j)),
            "--no-cache" => {
                opts.no_cache = true;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_reachability(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_rust_encapsulation_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "rust-encapsulation");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = RustEncapsulationOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--crate" => cur.val("--crate").map(|v| opts.crates.push(v.to_owned())),
            "--validated-struct" => cur
                .val("--validated-struct")
                .map(|v| opts.validated_structs.push(v.to_owned())),
            "--check-facades" => {
                opts.check_facades = true;
                Ok(())
            }
            "--rustdoc-json" => cur
                .val("--rustdoc-json")
                .map(|v| opts.rustdoc_json_files.push(PathBuf::from(v))),
            "--jobs" => cur.parse_pos_usize("--jobs").map(|j| opts.jobs = Some(j)),
            "--no-cache" => {
                opts.no_cache = true;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_rust_encapsulation(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_hazards_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "hazards");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = HazardsOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--file" => cur.val("--file").map(|v| opts.stpa_file = PathBuf::from(v)),
            "--min-expect-len" => cur
                .parse_pos_usize("--min-expect-len")
                .map(|n| opts.min_expect_len = n),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_hazards(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_rust_purity_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "rust-purity");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = RustPurityOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--crate" => cur.val("--crate").map(|v| opts.crates.push(v.to_owned())),
            "--target" => cur.val("--target").map(|v| v.clone_into(&mut opts.target)),
            "--cargo-bin" => cur
                .val("--cargo-bin")
                .map(|v| opts.cargo_bin = Some(v.to_owned())),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_rust_purity(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_crate_disjoint_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "crate-disjoint");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = CrateDisjointOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--monitor" => cur
                .val("--monitor")
                .map(|v| opts.monitor_crates.push(v.to_owned())),
            "--monitored" => cur
                .val("--monitored")
                .map(|v| opts.monitored_crates.push(v.to_owned())),
            "--allow-shared" => cur
                .val("--allow-shared")
                .map(|v| opts.allow_shared.push(v.to_owned())),
            "--metadata" => cur
                .val("--metadata")
                .map(|v| opts.metadata_file = Some(PathBuf::from(v))),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_crate_disjoint(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_kernel_anchors_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "kernel-anchors");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = KernelAnchorsOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--manifest" => cur
                .val("--manifest")
                .map(|v| opts.manifest = Some(PathBuf::from(v))),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_kernel_anchors(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_clean_room_oracle_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let split = args.iter().position(|&a| a == "--").unwrap_or(args.len());
    let mut cur = ArgCursor::new(&args[..split], "clean-room-oracle");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = CleanRoomOracleOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--script" => cur
                .val("--script")
                .map(|v| opts.scripts.push(PathBuf::from(v))),
            "--guards" => cur
                .val("--guards")
                .map(|v| opts.guards_path = PathBuf::from(v)),
            "--allow-import" => cur
                .val("--allow-import")
                .map(|v| opts.allow_imports.push(v.to_owned())),
            "--static-only" => {
                opts.static_only = true;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    opts.command = args
        .get(split + 1..)
        .unwrap_or(&[])
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let rep = evaluate_clean_room_oracle(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_query_amplification_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let split = args.iter().position(|&a| a == "--").unwrap_or(args.len());
    let mut cur = ArgCursor::new(&args[..split], "query-amplification");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = QueryAmplificationOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--trace" => cur
                .val("--trace")
                .map(|v| opts.trace_file = Some(PathBuf::from(v))),
            "--max-delta" => cur
                .parse_val::<usize>("--max-delta")
                .map(|n| opts.max_delta = n),
            "--max-ratio" => cur.parse_pos_f64("--max-ratio").map(|f| opts.max_ratio = f),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    opts.command = args
        .get(split + 1..)
        .unwrap_or(&[])
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let rep = evaluate_query_amplification(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_eval_falsify_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "eval-falsify");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = EvalFalsifyOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--suite" => cur
                .val("--suite")
                .map(|v| opts.suite = Some(PathBuf::from(v))),
            "--noop-cmd" => cur
                .val("--noop-cmd")
                .and_then(split_cmd_string)
                .map(|c| opts.noop_cmd = Some(c)),
            "--oracle-cmd" => cur
                .val("--oracle-cmd")
                .and_then(split_cmd_string)
                .map(|c| opts.oracle_cmd = Some(c)),
            "--bench-cmd" => cur
                .val("--bench-cmd")
                .and_then(split_cmd_string)
                .map(|c| opts.bench_cmd = Some(c)),
            "--bench-small-cmd" => cur
                .val("--bench-small-cmd")
                .and_then(split_cmd_string)
                .map(|c| opts.bench_small_cmd = Some(c)),
            "--bench-large-cmd" => cur
                .val("--bench-large-cmd")
                .and_then(split_cmd_string)
                .map(|c| opts.bench_large_cmd = Some(c)),
            "--bench-n" => cur.parse_pos_usize("--bench-n").map(|n| opts.bench_n = n),
            "--bench-runs" => cur
                .parse_pos_usize("--bench-runs")
                .map(|n| opts.bench_runs = n),
            "--min-scale" => cur.parse_pos_f64("--min-scale").map(|f| opts.min_scale = f),
            "--max-scale" => cur.parse_pos_f64("--max-scale").map(|f| opts.max_scale = f),
            "--parity-runs" => cur
                .parse_pos_usize("--parity-runs")
                .map(|n| opts.parity_runs = n),
            "--skip-parity" => {
                opts.check_parity = false;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = evaluate_eval_falsify(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_cov_rust_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "cov-rust");
    let (mut root_arg, mut json) = (None, false);
    let mut opts = ratchet_core::quality_ops::cov_rust::CovRustOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--json-report" => cur
                .val("--json-report")
                .map(|v| opts.json_reports.push(PathBuf::from(v))),
            "--lcov" => cur
                .val("--lcov")
                .map(|v| opts.lcov_reports.push(PathBuf::from(v))),
            "--io-try-branch-mode" => {
                opts.io_try_branch_mode = true;
                Ok(())
            }
            "--io-crate" => cur
                .val("--io-crate")
                .map(|v| opts.io_crates.push(v.to_owned())),
            "--min-line" => cur
                .parse_val::<f64>("--min-line")
                .map(|v| opts.min_line = v),
            "--min-branch" => cur
                .parse_val::<f64>("--min-branch")
                .map(|v| opts.min_branch = v),
            "--changed" => cur
                .val("--changed")
                .map(|v| opts.changed_files.push(v.to_owned())),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep =
        ratchet_core::quality_ops::cov_rust::evaluate_cov_rust(&resolve_root(cwd, root_arg), &opts);
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_mutants_catalog_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "mutants-catalog");
    let (mut root_arg, mut catalog, mut build_cmd, mut json) =
        (None, PathBuf::from("quality/mutants.tsv"), None, false);
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--catalog" => cur.val("--catalog").map(|v| catalog = PathBuf::from(v)),
            "--build-cmd" => cur.val("--build-cmd").map(|v| build_cmd = Some(v)),
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let rep = ratchet_core::quality_ops::semantic_mutants::run_mutants_catalog(
        &resolve_root(cwd, root_arg),
        &catalog,
        build_cmd,
        &ratchet_core::runner::SystemExecutor,
    );
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_ts_mutants_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "ts-mutants");
    let (mut root_arg, mut filter_cosmetic, mut json) = (None, true, false);
    let mut files = Vec::new();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--file" => cur.val("--file").map(|v| files.push(v.to_owned())),
            "--no-filter-cosmetic" => {
                filter_cosmetic = false;
                Ok(())
            }
            "--json" => {
                json = true;
                Ok(())
            }
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    if files.is_empty() {
        return usage_err(
            stderr,
            "ratchet quality ts-mutants: pass at least one --file <p>",
        );
    }
    let root = resolve_root(cwd, root_arg);
    let mut loaded = Vec::with_capacity(files.len());
    for rel in files {
        match std::fs::read_to_string(root.join(&rel)) {
            Ok(src) => loaded.push((rel, src)),
            Err(err) => return usage_err(stderr, &format!("{rel}: {err}")),
        }
    }
    let rep = ratchet_core::quality_ops::semantic_mutants::run_ts_hunk_mutants(
        &root,
        &loaded,
        filter_cosmetic,
        &ratchet_core::runner::SystemExecutor,
    );
    emit_result(
        rep.ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

pub fn run_quality_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        [] => {
            let _ = writeln!(stdout, "{}", crate::help::usage("quality"));
            ExitCode::Ok
        }
        ["metrics", rest @ ..] => run_metrics_cmd(rest, cwd, stdout, stderr),
        ["hotspot-complexity", rest @ ..] => run_hotspot_complexity_cmd(rest, cwd, stdout, stderr),
        ["diff-clones", rest @ ..] => run_diff_clones_cmd(rest, cwd, stdout, stderr),
        ["diff-coverage", rest @ ..] => run_diff_coverage_cmd(rest, cwd, stdout, stderr),
        ["cov-rust", rest @ ..] => run_cov_rust_cmd(rest, cwd, stdout, stderr),
        ["mutants-catalog", rest @ ..] => run_mutants_catalog_cmd(rest, cwd, stdout, stderr),
        ["ts-mutants", rest @ ..] => run_ts_mutants_cmd(rest, cwd, stdout, stderr),
        ["mutate-hunks", rest @ ..] => run_mutate_hunks_cmd(rest, cwd, stdout, stderr),
        ["reachability", rest @ ..] => run_reachability_cmd(rest, cwd, stdout, stderr),
        ["rust-encapsulation", rest @ ..] => run_rust_encapsulation_cmd(rest, cwd, stdout, stderr),
        ["hazards", rest @ ..] => run_hazards_cmd(rest, cwd, stdout, stderr),
        ["rust-purity", rest @ ..] => run_rust_purity_cmd(rest, cwd, stdout, stderr),
        ["crate-disjoint", rest @ ..] => run_crate_disjoint_cmd(rest, cwd, stdout, stderr),
        ["kernel-anchors", rest @ ..] => run_kernel_anchors_cmd(rest, cwd, stdout, stderr),
        ["clean-room-oracle", rest @ ..] => run_clean_room_oracle_cmd(rest, cwd, stdout, stderr),
        ["query-amplification", rest @ ..] => {
            run_query_amplification_cmd(rest, cwd, stdout, stderr)
        }
        ["eval-falsify", rest @ ..] => run_eval_falsify_cmd(rest, cwd, stdout, stderr),
        ["parser-fuzz", rest @ ..] => run_parser_fuzz_cmd(rest, cwd, stdout, stderr),
        other @ [first, ..] => handlers::dispatch_handler(other, cwd, stdin, stdout, stderr)
            .unwrap_or_else(|| {
                usage_err(
                    stderr,
                    &format!("ratchet quality: unknown subcommand '{first}' (try --help)"),
                )
            }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Cursor, Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    use ratchet_core::ExitCode;
    use ratchet_core::runner::SystemExecutor;

    use crate::run_in_dir;

    static CLI_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let id = CLI_SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-cli-{prefix}-{}-{stamp}-{id}",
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

    fn invoke(cwd: &Path, args: &[&str], stdin_data: &str) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut stdin = Cursor::new(stdin_data.as_bytes().to_vec());
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_in_dir(
            &owned,
            cwd,
            &SystemExecutor,
            &mut stdin,
            &mut stdout,
            &mut stderr,
        );
        (
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )
    }

    #[test]
    fn cli_help_and_dispatch_coverage() {
        let cwd = temp_dir("help");
        let (c0, out0, _) = invoke(&cwd, &["--help"], "");
        assert_eq!(c0, ExitCode::Ok);
        assert!(out0.contains("quality <subcommand>"));

        let (c1, out1, _) = invoke(&cwd, &["quality"], "");
        assert_eq!(c1, ExitCode::Ok);
        assert!(out1.starts_with("Usage: ratchet quality <subcommand>"));
        assert!(out1.contains("\n  coverage-groups --report <path>"));
        assert!(out1.contains("\n  parser-fuzz [--mode <parser|lister>]"));

        let (c2, _, _) = invoke(&cwd, &["quality", "unknown-cmd"], "");
        assert_eq!(c2, ExitCode::Usage);
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn cli_all_quality_subcommands_happy_and_error_paths() -> Result<(), Box<dyn std::error::Error>>
    {
        let cwd = temp_dir("all");
        let _ = Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&cwd)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.name", "T"])
            .current_dir(&cwd)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.email", "t@e.com"])
            .current_dir(&cwd)
            .output();

        write_rel(&cwd, "src/a.rs", "pub fn a() -> i32 { 1 }\n");
        write_rel(
            &cwd,
            "quality/thresholds.toml",
            "[rust.coverage.core]\npaths = [\"src/**\"]\nline = 50.0\nbranch = 50.0\n",
        );
        write_rel(&cwd, "lcov.info", "SF:src/a.rs\nDA:1,1\nend_of_record\n");
        write_rel(
            &cwd,
            "tests/test_good.py",
            "def test_ok():\n    assert 2 + 2 == 4\n",
        );
        write_rel(&cwd, "tests/test_bad.py", "def test_empty():\n    pass\n");
        write_rel(
            &cwd,
            "ratchet.toml",
            "[coverage.core]\npaths = [\"src/**\"]\n",
        );
        let _ = Command::new("git")
            .args(["add", "."])
            .current_dir(&cwd)
            .output();
        let _ = Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(&cwd)
            .output();

        let root_s = cwd.to_string_lossy().into_owned();

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "coverage-groups",
                    "--root",
                    &root_s,
                    "--report",
                    "lcov.info",
                    "--write",
                    "--check-unrecorded",
                    "--ignore",
                    "tests/**",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "coverage-groups", "--only", "nope/**"],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(&cwd, &["quality", "coverage-groups", "--bad"], "").0,
            ExitCode::Usage
        );

        write_rel(&cwd, "items.txt", "src/a.rs\nsrc/b.rs\n");
        write_rel(&cwd, "weights.json", r#"{"src/a.rs":2.0}"#);
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-plan",
                    "--root",
                    &root_s,
                    "--input",
                    "items.txt",
                    "--glob",
                    "src/**",
                    "--exclude",
                    "none",
                    "--shard",
                    "1/2",
                    "--weights",
                    "weights.json",
                    "--weight",
                    "src/b.rs=1",
                    "--balance",
                    "--format",
                    "lines"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "mutation-plan", "--format", "csv"],
                "src/a.rs\n"
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "mutation-plan", "--format", "diff", "src/a.rs"],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "mutation-plan", "--format", "bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "mutation-plan", "--input", "missing.txt"],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-plan",
                    "--weights",
                    "missing.json",
                    "src/a.rs"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(&cwd, &["quality", "mutation-plan", "--bad"], "").0,
            ExitCode::Usage
        );

        write_rel(
            &cwd,
            "reg.toml",
            "[[survivor]]\ntool = \"m\"\nidentity = \"src/a.rs:Op:x@1:1-1:2\"\nfunction_hash = \"sha256:abc\"\nreason = \"equivalent mutant reason long enough\"\ndate = 2026-04-01\n",
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-survivors",
                    "--root",
                    &root_s,
                    "--register",
                    "reg.toml",
                    "--tool",
                    "m",
                    "--only",
                    "src/a.rs",
                    "--black-box-prefix",
                    "tests/",
                    "--min-black-box-kill-rate",
                    "0.0",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "mutation-survivors", "--mutants", "-"],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-survivors",
                    "--mutants",
                    "missing.jsonl"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-survivors",
                    "--changed",
                    "--ranges",
                    "--base",
                    "HEAD"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "mutation-survivors", "--ranges"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-survivors",
                    "--min-black-box-kill-rate",
                    "2.0"
                ],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "mutation-survivors", "--bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "mutation-survivors", "--only"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-survivors",
                    "--root",
                    &root_s,
                    "--register",
                    "reg.toml",
                    "--tool",
                    "m",
                    "--only",
                    "src/a.rs",
                    "src/b.rs",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "changed-tests",
                    "all",
                    "--include-tier1",
                    "--list",
                    "--check-coverage",
                    "--max-unmapped",
                    "99",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "changed-tests", "--max-unmapped", "nope"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "changed-tests", "--bad"], "").0,
            ExitCode::Usage
        );

        write_rel(
            &cwd,
            "junit.xml",
            "<testsuite><testcase file=\"tests/ok.py\" name=\"ok\"/><testcase file=\"tests/bad.py\" name=\"bad\"><failure message=\"boom\"/></testcase></testsuite>",
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-counts",
                    "--root",
                    &root_s,
                    "--report",
                    "junit.xml",
                    "--write",
                    "--base",
                    "HEAD",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "test-counts", "--head", "1", "--base-count", "2"],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(&cwd, &["quality", "test-counts"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "test-counts", "--bad"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-stability",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--runs",
                    "1",
                    "--seed",
                    "5",
                    "--",
                    "sh",
                    "-c",
                    "test {seed} -eq 5"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-stability",
                    "--changed",
                    "--",
                    "sh",
                    "-c",
                    "echo {seed}"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-stability",
                    "--",
                    "sh",
                    "-c",
                    "echo {seed} && exit 1"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-stability",
                    "--runs",
                    "0",
                    "--",
                    "echo",
                    "{seed}"
                ],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "test-stability", "--"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "test-stability", "--bad"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "junit-slice",
                    "--report",
                    "junit.xml",
                    "--match",
                    "tests/ok.py",
                    "--no-skipped",
                    "--allow-skipped-prefix",
                    "x",
                    "--allow-skipped-reason",
                    "y",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "junit-slice",
                    "--report",
                    "junit.xml",
                    "--allow-skipped",
                    "--match",
                    "tests/bad.py"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "junit-slice",
                    "--report",
                    "junit.xml",
                    "--check-skipped"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "junit-slice", "--allow-skipped", "--no-skipped"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "junit-slice"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "junit-slice", "--bad"], "").0,
            ExitCode::Usage
        );

        write_rel(&cwd, "err.json", r#"{"error":"ok"}"#);
        write_rel(
            &cwd,
            "s1.json",
            r#"{"version":"1.0.0","fields":{"a":"string"}}"#,
        );
        write_rel(&cwd, "targets.txt", "https://example.com\n");
        write_rel(&cwd, "dist/a.js", "12345");
        write_rel(
            &cwd,
            "bud.toml",
            "total_max_bytes = 100\n[budgets]\n\"dist/*.js\" = 100\n",
        );
        assert_eq!(
            invoke(&cwd, &["quality", "high-assurance"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "high-assurance", "bogus"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-error-envelope",
                    "--sample",
                    "err.json",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "high-assurance", "check-error-envelope", "--bad"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-wire-compat",
                    "--base-schema",
                    "s1.json",
                    "--head-schema",
                    "s1.json",
                    "--base-version",
                    "1.0.0",
                    "--head-version",
                    "1.0.0",
                    "--reader-cmd",
                    "true",
                    "--payload",
                    "err.json",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "high-assurance", "check-wire-compat"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "high-assurance", "check-wire-compat", "--bad"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-ssrf",
                    "--target",
                    "https://example.com",
                    "--targets-file",
                    "targets.txt",
                    "--allow-schemes",
                    "http,https",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-ssrf-target",
                    "--targets-file",
                    "missing.txt"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "high-assurance", "check-ssrf", "--bad"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-bundle-budget",
                    "--root",
                    &root_s,
                    "--config",
                    "bud.toml",
                    "--budget",
                    "dist/*.js=50",
                    "--total-max",
                    "100",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-bundle-budget",
                    "--budget",
                    "bad"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "high-assurance", "check-bundle-budget", "--bad"],
                ""
            )
            .0,
            ExitCode::Usage
        );

        write_rel(&cwd, "o.py", "def ok():\n    assert 1 == 1\n");
        assert_eq!(
            invoke(&cwd, &["quality", "anti-tautology"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "anti-tautology",
                    "check",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--allow-skip-reason",
                    "ok",
                    "--json",
                    "tests/test_good.py"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "anti-tautology", "tests/test_bad.py"],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(&cwd, &["quality", "anti-tautology", "check"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "anti-tautology", "check", "--bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "anti-tautology",
                    "oracle-independence",
                    "--oracle",
                    "o.py",
                    "--impl",
                    "tests/test_bad.py",
                    "--max-similarity",
                    "0.9",
                    "--shingle-size",
                    "3",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "anti-tautology", "oracle-independence"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "anti-tautology", "oracle-independence", "--bad"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "anti-tautology",
                    "verify-oracle",
                    "--oracle",
                    "o.py",
                    "--root",
                    &root_s,
                    "--json",
                    "--cmd",
                    "python3",
                    "-B",
                    "-c",
                    "import o; o.ok()"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "anti-tautology", "verify-oracle"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "anti-tautology", "verify-oracle", "--bad"],
                ""
            )
            .0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-tamper",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--head",
                    "",
                    "--fail",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "test-tamper", "--bad"], "").0,
            ExitCode::Usage
        );

        write_rel(&cwd, "ticket.md", "# T\n");
        write_rel(&cwd, "GLOSSARY.md", "# G\n");
        write_rel(&cwd, "dispute.md", "# D\n");
        assert_eq!(invoke(&cwd, &["quality", "holdout"], "").0, ExitCode::Usage);
        assert_eq!(
            invoke(&cwd, &["quality", "holdout", "bogus"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "holdout", "lock"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "holdout", "lock", "--bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "holdout",
                    "lock",
                    "--slug",
                    "s1",
                    "--paths",
                    "tests/test_good.py",
                    "--prove-red-cmd",
                    "sh",
                    "-c",
                    "echo boom && exit 1",
                    "--expect",
                    "boom",
                    "--verdict",
                    "v.json",
                    "--root",
                    &root_s,
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality", "holdout", "verify", "--slug", "s1", "--root", &root_s
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "holdout", "status", "--root", &root_s],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "holdout", "unlock"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "holdout",
                    "unlock",
                    "--slug",
                    "s1",
                    "--dispute",
                    "dispute.md",
                    "--root",
                    &root_s
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "holdout", "context"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "holdout",
                    "context",
                    "--ticket",
                    "ticket.md",
                    "--glossary",
                    "GLOSSARY.md",
                    "--adr-dir",
                    "docs",
                    "--interfaces",
                    "src/a.rs",
                    "--root",
                    &root_s
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );

        assert_eq!(
            invoke(
                &cwd,
                &["quality", "universe", "--root", &root_s, "--json"],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "universe", "--bad"], "").0,
            ExitCode::Usage
        );
        let nogit = temp_dir("nogit");
        assert_eq!(
            invoke(&nogit, &["quality", "mutation-survivors", "--changed"], "").0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&nogit, &["quality", "universe"], "").0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&nogit);

        assert_eq!(
            invoke(&cwd, &["quality", "test-counts", "--root"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "test-counts", "--head", "bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-bundle-budget",
                    "--total-max",
                    "bad"
                ],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke", "--seconds", "bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke", "--seconds", "0"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke", "--concurrency", "bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "test-stability", "--seed", "999999999999"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        write_rel(&cwd, "targets.txt", "https://1.1.1.1/\n");
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-ssrf",
                    "--target",
                    "https://1.1.1.1/"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-ssrf",
                    "--targets-file",
                    "targets.txt"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-tamper",
                    "--root",
                    &root_s,
                    "--head",
                    "HEAD"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        write_rel(
            &cwd,
            "docs/adr/0001-t.md",
            "---\ntripwires:\n  - kind: command\n    command: [\"true\"]\n---\n",
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "adr-tripwires",
                    "--root",
                    &root_s,
                    "--run-commands",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        write_rel(&cwd, "ratchet.toml", "bad = [");
        assert_eq!(
            invoke(&cwd, &["quality", "universe", "--root", &root_s], "").0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "adr-tripwires",
                    "--check-loop-breaker",
                    "--gate",
                    "test",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "adr-tripwires", "--bad"], "").0,
            ExitCode::Usage
        );

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let srv = thread::spawn(move || {
            for mut sock in listener.incoming().take(2).flatten() {
                let mut buf = [0u8; 256];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        let url = format!("http://{addr}/ok");
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "load-smoke",
                    "--url",
                    &url,
                    "--concurrency",
                    "1",
                    "--requests",
                    "2",
                    "--seconds",
                    "1",
                    "--min-requests",
                    "2",
                    "--timeout",
                    "2",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        let _ = srv.join();
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke", "--concurrency", "0"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke", "--bad"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &["quality", "parser-fuzz", "--list-corpus", "--json"],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "parser-fuzz",
                    "--mode",
                    "parser",
                    "--timeout",
                    "2",
                    "--extension",
                    ".txt",
                    "--",
                    "sh",
                    "-c",
                    "exit 0"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "parser-fuzz",
                    "--mode",
                    "lister",
                    "--",
                    "sh",
                    "-c",
                    "exit 0"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "parser-fuzz", "--mode", "bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "parser-fuzz"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "parser-fuzz", "--bad"], "").0,
            ExitCode::Usage
        );

        // load-smoke --health-only / --ready / --until-stopped branches
        assert_eq!(
            super::handlers::resolve_until_stopped_arg(false, None, None, None),
            Ok(None)
        );
        assert!(super::handlers::resolve_until_stopped_arg(true, None, None, None).is_err());
        assert!(super::handlers::resolve_until_stopped_arg(true, Some("a"), None, None).is_err());
        assert!(
            super::handlers::resolve_until_stopped_arg(true, Some("a"), Some("b"), Some("bad"))
                .is_err()
        );
        assert!(
            super::handlers::resolve_until_stopped_arg(true, Some("a"), Some("b"), Some("0"))
                .is_err()
        );
        assert!(
            super::handlers::resolve_until_stopped_arg(true, Some("a"), Some("b"), Some("1.5"))
                .is_ok_and(|c| c.is_some())
        );
        assert_eq!(
            invoke(&cwd, &["quality", "load-smoke", "--health-only"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "load-smoke",
                    "--ready",
                    "not-a-url",
                    "--health-only"
                ],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "load-smoke",
                    "--url",
                    "http://127.0.0.1:1/health",
                    "--ready",
                    "http://127.0.0.1:1/health",
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "load-smoke",
                    "--until-stopped",
                    "--url",
                    "http://127.0.0.1:1/a"
                ],
                ""
            )
            .0,
            ExitCode::Usage
        );
        let (ho_code, ho_out, _) = invoke(
            &cwd,
            &[
                "quality",
                "load-smoke",
                "--ready",
                "http://127.0.0.1:1/health",
                "--health-only",
                "--requests",
                "1",
                "--min-requests",
                "0",
                "--timeout",
                "0.05",
            ],
            "",
        );
        assert_eq!(ho_code, ExitCode::Error);
        assert!(ho_out.contains("load-smoke: health only:"));

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "test-stability",
                    "--suite",
                    "unit",
                    "--",
                    "echo",
                    "{seed}",
                ],
                "",
            )
            .0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&cwd);
        Ok(())
    }

    fn setup_r4_cli_repo(tag: &str) -> PathBuf {
        let cwd = temp_dir(tag);
        let _ = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&cwd)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.name", "T"])
            .current_dir(&cwd)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.email", "t@e"])
            .current_dir(&cwd)
            .output();
        write_rel(
            &cwd,
            "ratchet.toml",
            "[project]\nname = \"d\"\nschema_version = 1\nlifecycle = \"draft\"\n",
        );
        write_rel(&cwd, "src/a.rs", "pub fn f(x: i32) -> i32 { x + 1 }\n");
        write_rel(
            &cwd,
            "src/a_tests.rs",
            "#[test]\nfn t() { assert_eq!(2, 2); }\n",
        );
        write_rel(&cwd, "lcov.info", "SF:src/a.rs\nDA:1,1\nend_of_record\n");
        write_rel(
            &cwd,
            "s_base.json",
            r#"{"version":"1.0.0-draft","fields":{"a":"string"}}"#,
        );
        write_rel(
            &cwd,
            "s_head.json",
            r#"{"version":"1.0.0-draft","fields":{}}"#,
        );
        let _ = Command::new("git")
            .args(["add", "."])
            .current_dir(&cwd)
            .output();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&cwd)
            .output();
        cwd
    }

    #[test]
    fn cli_r4_metrics_hotspots_and_clones_commands() {
        let cwd = setup_r4_cli_repo("r4-met");
        let root_s = cwd.to_string_lossy().into_owned();
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "metrics",
                    "--root",
                    &root_s,
                    "--include-tests",
                    "--report-only",
                    "--max-cognitive",
                    "20",
                    "--max-cyclomatic",
                    "20",
                    "--max-halstead-volume",
                    "1000",
                    "--max-halstead-difficulty",
                    "30",
                    "--max-halstead-bugs",
                    "0.5",
                    "--max-halstead-effort",
                    "50000",
                    "--max-nesting",
                    "5",
                    "--max-params",
                    "6",
                    "--max-lcom4",
                    "4",
                    "--max-fanout",
                    "20",
                    "--json",
                    "src/a.rs",
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        let outside = temp_dir("r4-outside");
        let (rel_code, rel_out, _) = invoke(
            &outside,
            &[
                "quality", "metrics", "--root", &root_s, "--json", "src/a.rs",
            ],
            "",
        );
        assert_eq!(rel_code, ExitCode::Ok);
        assert!(rel_out.contains("\"scanned_files\":1"));
        assert_eq!(invoke(&cwd, &["quality", "metrics"], "").0, ExitCode::Ok);
        assert_eq!(
            invoke(&outside, &["quality", "metrics", &root_s], "").0,
            ExitCode::Ok
        );
        let bare_out = temp_dir("r4-bare-out");
        write_rel(&bare_out, "x.rs", "pub fn x() -> i32 { 1 }\n");
        let bare_s = bare_out.to_string_lossy().into_owned();
        assert_eq!(
            invoke(&outside, &["quality", "metrics", &bare_s], "").0,
            ExitCode::Ok
        );
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&bare_out);
        assert_eq!(
            invoke(&cwd, &["quality", "metrics", "--bad"], "").0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn cli_r4_hotspots_and_clones_commands() {
        let cwd = setup_r4_cli_repo("r4-hc");
        let root_s = cwd.to_string_lossy().into_owned();
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "hotspot-complexity",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--top",
                    "10",
                    "--window",
                    "50",
                    "--min-commits",
                    "1",
                    "--min-complexity",
                    "1",
                    "--json",
                    "src/a.rs",
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "hotspot-complexity", "--bad"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "diff-clones",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--min-tokens",
                    "20",
                    "--json",
                    "src"
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "diff-clones", "--bad"], "").0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn cli_r4_diff_cov_mutate_hunks_and_wire_lifecycle_commands() {
        let cwd = setup_r4_cli_repo("r4-mut");
        let root_s = cwd.to_string_lossy().into_owned();
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "diff-coverage",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--report",
                    "lcov.info",
                    "--min-pct",
                    "90",
                    "--ignore-rust-try-regions",
                    "--no-branches",
                    "--files",
                    "src/a.rs",
                    "--json",
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "diff-coverage", "src/a.rs"], "").0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "diff-coverage", "--min-pct", "120"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "diff-coverage", "--files"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "diff-coverage", "--bad"], "").0,
            ExitCode::Usage
        );

        write_rel(
            &cwd,
            "src/a_tests.rs",
            "#[test]\nfn t() { assert_eq!(3, 3); }\n",
        );
        write_rel(
            &cwd,
            "outcomes.json",
            r#"{"outcomes":[{"scenario":{"Mutant":{"file":"src/a.rs","genre":"FnValue","replacement":"0","span":{"start":{"line":1,"column":27},"end":{"line":1,"column":32}}}},"summary":"CaughtMutant"}]}"#,
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutate-hunks",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--include-paired-tests",
                    "--glob",
                    "src/**",
                    "--exclude",
                    "none",
                    "--shard",
                    "1/2",
                    "--min-per-shard",
                    "10",
                    "--out-diff",
                    "h.diff",
                    "--out-ranges",
                    "h.ranges",
                    "--outcomes",
                    "outcomes.json",
                    "--mutants-bin",
                    "true",
                    "--json",
                    "src/a.rs",
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "mutate-hunks", "--bad"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-plan",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--hunk-scoped",
                    "--include-paired-tests",
                    "--min-per-shard",
                    "5",
                    "--escalation",
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "mutation-plan", "--format", "json", "src/a.rs"],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "mutation-survivors",
                    "--root",
                    &root_s,
                    "--changed",
                    "--ranges",
                    "--include-paired-tests",
                    "--base",
                    "HEAD"
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-wire-compat",
                    "--root",
                    &root_s,
                    "--base-schema",
                    "s_base.json",
                    "--head-schema",
                    "s_head.json"
                ],
                "",
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-wire-compat",
                    "--lifecycle",
                    "deployed",
                    "--base-schema",
                    "s_base.json",
                    "--head-schema",
                    "s_head.json"
                ],
                "",
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "high-assurance",
                    "check-wire-compat",
                    "--lifecycle",
                    "bogus",
                    "--base-schema",
                    "s_base.json",
                    "--head-schema",
                    "s_head.json"
                ],
                "",
            )
            .0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn cli_pr_r6_verification_subcommands_cover_flags_and_errors() {
        let cwd = temp_dir("pr-r6-cli");
        let root_s = cwd.to_string_lossy().into_owned();

        write_rel(&cwd, "src/lib.rs", "pub fn live() {}\n");
        write_rel(&cwd, "src/main.rs", "fn main() { live(); }\n");
        write_rel(&cwd, "tests/b.rs", "fn b_test() {}\n");
        write_rel(
            &cwd,
            "specs/oracle.py",
            "import json\ndef live():\n    return 1\n",
        );
        write_rel(
            &cwd,
            "guards/manifest.toml",
            "[[group]]\nname = \"oracles\"\npaths = [\"specs/**\"]\n",
        );
        write_rel(
            &cwd,
            "quality/bites.toml",
            "[[bite]]\nname = \"b1\"\nexpect = \"concrete_err\"\n",
        );
        write_rel(
            &cwd,
            "docs/safety/stpa.md",
            "| H-1 | Loss | High |\n| UCA-1 | A | B | H-1 | LIVE | gate | `src/lib.rs::live` | `tests/b.rs::b_test` | `b1` |\n",
        );
        write_rel(
            &cwd,
            "quality/kernel-anchors.toml",
            "[[anchor]]\nname = \"live\"\nkernel = \"src/lib.rs::live\"\nreference = \"specs/oracle.py::live\"\ntest = \"tests/b.rs::b_test\"\n",
        );
        write_rel(
            &cwd,
            "doc.json",
            r#"{"root":0,"index":{"0":{"id":0,"crate_id":0,"name":"d","inner":{"module":{"is_crate":true}}},"1":{"id":1,"crate_id":0,"name":"live","visibility":"public","span":{"filename":"src/lib.rs","begin":[1,1],"end":[1,10]},"inner":{"function":{}}}}}"#,
        );
        write_rel(
            &cwd,
            "meta.json",
            r#"{"packages":[{"id":"m","name":"mon","manifest_path":"Cargo.toml"},{"id":"c","name":"com","manifest_path":"Cargo.toml"}],"resolve":{"nodes":[{"id":"m","deps":[]},{"id":"c","deps":[]}]}}"#,
        );
        write_rel(
            &cwd,
            "qamp.json",
            r#"{"cases":[{"name":"op","small_n":5,"small_queries":2,"large_n":50,"large_queries":2}]}"#,
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "reachability",
                    "--root",
                    &root_s,
                    "--crate",
                    "d",
                    "--entry-crate",
                    "e",
                    "--facade",
                    "f",
                    "--allow",
                    "a",
                    "--rustdoc-json",
                    "doc.json",
                    "--jobs",
                    "2",
                    "--no-cache",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "reachability", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "rust-encapsulation",
                    "--root",
                    &root_s,
                    "--crate",
                    "d",
                    "--validated-struct",
                    "S",
                    "--check-facades",
                    "--rustdoc-json",
                    "doc.json",
                    "--jobs",
                    "2",
                    "--no-cache",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "rust-encapsulation", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "hazards",
                    "--root",
                    &root_s,
                    "--file",
                    "docs/safety/stpa.md",
                    "--min-expect-len",
                    "6",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "hazards", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "rust-purity",
                    "--root",
                    &root_s,
                    "--crate",
                    "k",
                    "--target",
                    "wasm32-unknown-unknown",
                    "--cargo-bin",
                    "true",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "rust-purity", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "crate-disjoint",
                    "--root",
                    &root_s,
                    "--monitor",
                    "mon",
                    "--monitored",
                    "com",
                    "--allow-shared",
                    "kern",
                    "--metadata",
                    "meta.json",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "crate-disjoint", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "kernel-anchors",
                    "--root",
                    &root_s,
                    "--manifest",
                    "quality/kernel-anchors.toml",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "kernel-anchors", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "clean-room-oracle",
                    "--root",
                    &root_s,
                    "--script",
                    "specs/oracle.py",
                    "--guards",
                    "guards/manifest.toml",
                    "--allow-import",
                    "x",
                    "--static-only",
                    "--json",
                    "--",
                    "true"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "clean-room-oracle", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "query-amplification",
                    "--root",
                    &root_s,
                    "--max-delta",
                    "2",
                    "--max-ratio",
                    "1.5",
                    "--",
                    "sh",
                    "-c",
                    "echo 'QUERY_COUNT name=op n=5 queries=2'; echo 'QUERY_COUNT name=op n=50 queries=2'"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "query-amplification",
                    "--root",
                    &root_s,
                    "--trace",
                    "qamp.json",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&cwd, &["quality", "query-amplification", "--bogus"], "").0,
            ExitCode::Usage
        );

        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "eval-falsify",
                    "--root",
                    &root_s,
                    "--noop-cmd",
                    "false",
                    "--oracle-cmd",
                    "echo 'ok'",
                    "--bench-cmd",
                    "sh -c 'echo ELAPSED_MS={n}'",
                    "--bench-n",
                    "10",
                    "--bench-runs",
                    "1",
                    "--min-scale",
                    "8.5",
                    "--max-scale",
                    "11.5",
                    "--parity-runs",
                    "2",
                    "--json"
                ],
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "eval-falsify",
                    "--root",
                    &root_s,
                    "--suite",
                    "missing.json",
                    "--bench-small-cmd",
                    "true",
                    "--bench-large-cmd",
                    "true",
                    "--skip-parity"
                ],
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(
                &cwd,
                &["quality", "eval-falsify", "--noop-cmd", "'unclosed"],
                ""
            )
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "eval-falsify", "--noop-cmd", "   "], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "eval-falsify", "--bogus"], "").0,
            ExitCode::Usage
        );

        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn cli_cov_rust_and_mutants_catalog_cover_flags_and_errors() {
        let cwd = temp_dir("cov-mut-cli");
        let root_s = cwd.to_string_lossy().into_owned();
        let _ = fs::create_dir_all(cwd.join("crates/io/src"));
        let _ = fs::write(
            cwd.join("crates/io/src/lib.rs"),
            "fn f() { let _ = g()?; }\n",
        );
        let _ = fs::write(
            cwd.join("t.lcov"),
            "SF:crates/io/src/lib.rs\nDA:1,1\nBRDA:1,0,0,1\nBRDA:1,0,1,0\nend_of_record\n",
        );
        let _ = fs::write(
            cwd.join("t.json"),
            r#"{"data":[{"files":[{"filename":"crates/io/src/lib.rs","segments":[[1,1,1,true,true,false]],"branches":[[1,0,1,1,1,0]]}]}]}"#,
        );
        let (c_ok, out_ok, _) = invoke(
            &cwd,
            &[
                "quality",
                "cov-rust",
                "--root",
                &root_s,
                "--json-report",
                "t.json",
                "--lcov",
                "t.lcov",
                "--io-try-branch-mode",
                "--io-crate",
                "io",
                "--min-line",
                "100",
                "--min-branch",
                "100",
                "--changed",
                "crates/io/src/lib.rs",
                "--json",
            ],
            "",
        );
        assert_eq!(c_ok, ExitCode::Ok, "{out_ok}");
        assert!(out_ok.contains("\"ok\":true"));
        assert_eq!(
            invoke(&cwd, &["quality", "cov-rust", "--bad"], "").0,
            ExitCode::Usage
        );

        let _ = fs::write(cwd.join("a.rs"), "pub fn f() -> i32 { 1 }\n");
        let _ = fs::create_dir_all(cwd.join("quality"));
        let _ = fs::write(
            cwd.join("quality/mutants.tsv"),
            "id\tfile\told\tnew\ttest_cmd\nm1\ta.rs\t1\t2\tfalse\n",
        );
        let (mc_ok, mc_out, _) = invoke(
            &cwd,
            &[
                "quality",
                "mutants-catalog",
                "--root",
                &root_s,
                "--catalog",
                "quality/mutants.tsv",
                "--build-cmd",
                "true",
                "--json",
            ],
            "",
        );
        assert_eq!(mc_ok, ExitCode::Ok, "{mc_out}");
        assert!(mc_out.contains("\"KILLED\""));
        assert_eq!(
            invoke(&cwd, &["quality", "mutants-catalog", "--bad"], "").0,
            ExitCode::Usage
        );

        let _ = fs::create_dir_all(cwd.join("web"));
        let _ = fs::write(cwd.join("web/a.ts"), "export const label = 'ok';\n");
        let (ts_ok, ts_out, _) = invoke(
            &cwd,
            &[
                "quality",
                "ts-mutants",
                "--root",
                &root_s,
                "--file",
                "web/a.ts",
                "--no-filter-cosmetic",
                "--json",
            ],
            "",
        );
        assert_eq!(ts_ok, ExitCode::Ok, "{ts_out}");
        assert!(ts_out.contains("\"ok\":true"));
        assert_eq!(
            invoke(&cwd, &["quality", "ts-mutants"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&cwd, &["quality", "ts-mutants", "--bad"], "").0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(
                &cwd,
                &[
                    "quality",
                    "ts-mutants",
                    "--root",
                    &root_s,
                    "--file",
                    "no.ts"
                ],
                ""
            )
            .0,
            ExitCode::Usage
        );

        let _ = fs::remove_dir_all(&cwd);
    }
}
