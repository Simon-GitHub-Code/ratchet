use std::fs;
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
    ChangedTestsOptions, CoverageOptions, DEFAULT_MAX_SIMILARITY, DEFAULT_SHINGLE_SIZE,
    DiffClonesOptions, DiffCoverageOptions, HoldoutLockOptions, HotspotOptions, JunitSliceOptions,
    LoadSmokeOptions, LoopBreakerPrompt, MetricsCeilingsOverride, MetricsOptions,
    MutateHunksOptions, MutationPlanFormat, MutationPlanOptions, MutationSurvivorsOptions,
    ParserFuzzMode, ParserFuzzOptions, TestCountsOptions, TestStabilityOptions, TripwireEvaluation,
    UntilStoppedConfig, WireCompatOptions, audit_universe, changed_mutation_scope,
    check_anti_tautology_paths, check_bundle_budget, check_error_envelopes, check_loop_breaker,
    check_oracle_independence, check_ssrf_targets, check_wire_compat, detect_test_tamper,
    discover_paired_product_targets, evaluate_adr_tripwires, evaluate_code_metrics,
    evaluate_coverage_groups, evaluate_diff_clones, evaluate_diff_coverage,
    evaluate_hotspot_complexity, evaluate_junit_slice, evaluate_mutation_survivors,
    evaluate_test_counts, holdout_context, holdout_lock, holdout_status, holdout_unlock,
    holdout_verify, load_bundle_budget_config, load_mutation_weights, parse_budget_spec,
    parse_load_target, parse_shard_spec, parse_weight_spec, parser_fuzz_corpus,
    plan_or_run_mutate_hunks, render_loop_breaker_text, render_tripwire_evaluations_text,
    resolve_load_smoke_targets, run_changed_tests, run_load_smoke, run_mutation_plan,
    run_parser_fuzz, run_test_stability, verify_oracle,
};

struct ArgCursor<'a> {
    args: &'a [&'a str],
    idx: usize,
    sub: &'a str,
}

impl<'a> ArgCursor<'a> {
    const fn new(args: &'a [&'a str], sub: &'a str) -> Self {
        Self { args, idx: 0, sub }
    }

    fn next(&mut self) -> Option<&'a str> {
        let val = self.args.get(self.idx).copied()?;
        self.idx += 1;
        Some(val)
    }

    fn val(&mut self, flag: &str) -> Result<&'a str, String> {
        match self.next() {
            Some(v) => Ok(v),
            None => Err(format!(
                "ratchet quality {}: {flag} requires a value",
                self.sub
            )),
        }
    }

    fn parse_val<T: std::str::FromStr>(&mut self, flag: &str) -> Result<T, String> {
        let raw = self.val(flag)?;
        match raw.parse::<T>() {
            Ok(v) => Ok(v),
            Err(_) => Err(format!(
                "ratchet quality {}: invalid {flag} '{raw}'",
                self.sub
            )),
        }
    }

    fn parse_pos_usize(&mut self, flag: &str) -> Result<usize, String> {
        let n = self.parse_val::<usize>(flag)?;
        if n > 0 {
            Ok(n)
        } else {
            Err(format!("{flag} must be positive"))
        }
    }

    fn parse_pos_f64(&mut self, flag: &str) -> Result<f64, String> {
        let f = self.parse_val::<f64>(flag)?;
        if f.is_finite() && f > 0.0 {
            Ok(f)
        } else {
            Err(format!("{flag} must be positive"))
        }
    }

    fn multi_until_flag(&mut self, stops: &[&str]) -> Vec<String> {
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

    fn unexpected(&self, other: &str) -> String {
        format!(
            "ratchet quality {}: unexpected argument '{other}'",
            self.sub
        )
    }
}

fn resolve_root(cwd: &Path, override_root: Option<&str>) -> PathBuf {
    override_root.map_or_else(
        || cwd.to_path_buf(),
        |r| {
            let p = PathBuf::from(r);
            if p.is_absolute() { p } else { cwd.join(p) }
        },
    )
}

fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { cwd.join(p) }
}

fn usage_err(stderr: &mut dyn Write, msg: &str) -> ExitCode {
    let _ = writeln!(stderr, "{msg}");
    ExitCode::Usage
}

fn emit_result(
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

fn run_coverage_groups_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "coverage-groups");
    let (
        mut root_arg,
        mut reports,
        mut write_back,
        mut check_unrecorded,
        mut only,
        mut ignore,
        mut json,
    ) = (
        None,
        Vec::new(),
        false,
        false,
        Vec::new(),
        Vec::new(),
        false,
    );
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--report" => cur.val("--report").map(|v| reports.push(PathBuf::from(v))),
            "--write" => {
                write_back = true;
                Ok(())
            }
            "--check-unrecorded" => {
                check_unrecorded = true;
                Ok(())
            }
            "--only" => cur.val("--only").map(|v| only.push(v.to_owned())),
            "--ignore" => cur.val("--ignore").map(|v| ignore.push(v.to_owned())),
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
    let report = evaluate_coverage_groups(
        &resolve_root(cwd, root_arg),
        &CoverageOptions {
            reports,
            write_back,
            check_unrecorded,
            only,
            ignore,
        },
    );
    emit_result(
        report.ok,
        &report.format_text(),
        &report.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn parse_mutation_plan_format(raw: &str) -> Result<MutationPlanFormat, String> {
    match raw {
        "lines" => Ok(MutationPlanFormat::Lines),
        "csv" => Ok(MutationPlanFormat::Csv),
        "diff" => Ok(MutationPlanFormat::Diff),
        "json" => Ok(MutationPlanFormat::Json),
        _ => Err(format!(
            "ratchet quality mutation-plan: invalid --format '{raw}'"
        )),
    }
}

fn run_mutation_plan_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "mutation-plan");
    let (mut root_arg, mut input, mut weights_path) = (None, None, None);
    let mut cli_weights = Vec::new();
    let mut opts = MutationPlanOptions::default();
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| opts.base = Some(v.to_owned())),
            "--input" => cur.val("--input").map(|v| input = Some(PathBuf::from(v))),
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
            "--hunk-scoped" => {
                opts.hunk_scoped = true;
                Ok(())
            }
            "--include-paired-tests" => {
                opts.include_paired_tests = true;
                Ok(())
            }
            "--escalation" | "--json" => {
                opts.format = MutationPlanFormat::Json;
                Ok(())
            }
            "--weights" => cur
                .val("--weights")
                .map(|v| weights_path = Some(PathBuf::from(v))),
            "--weight" => cur
                .val("--weight")
                .and_then(parse_weight_spec)
                .map(|p| cli_weights.push(p)),
            "--balance" => {
                opts.balance = true;
                Ok(())
            }
            "--format" => cur
                .val("--format")
                .and_then(parse_mutation_plan_format)
                .map(|f| opts.format = f),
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
    let root = resolve_root(cwd, root_arg);
    if opts.items.is_empty() {
        if let Some(ip) = input {
            let Ok(text) = fs::read_to_string(resolve_path(&root, &ip.to_string_lossy())) else {
                let _ = writeln!(stderr, "ratchet quality mutation-plan: cannot read input");
                return ExitCode::Error;
            };
            opts.items = text.lines().map(str::to_owned).collect();
        } else if !opts.hunk_scoped && !opts.include_paired_tests {
            let mut raw = String::new();
            let _ = stdin.read_to_string(&mut raw);
            opts.items = raw.lines().map(str::to_owned).collect();
        }
    }
    if let Some(wp) = weights_path {
        match load_mutation_weights(&resolve_path(&root, &wp.to_string_lossy())) {
            Ok(w) => opts.weights = w,
            Err(e) => {
                let _ = writeln!(stderr, "ratchet quality mutation-plan: {e}");
                return ExitCode::Error;
            }
        }
    }
    for (k, v) in cli_weights {
        opts.weights.insert(k, v);
    }
    let rendered = run_mutation_plan(&root, &opts);
    let _ = write!(stdout, "{rendered}");
    ExitCode::Ok
}

fn emit_changed_mutation_scope(
    root: &Path,
    base: Option<&str>,
    ranges: bool,
    paired: bool,
    stdout: &mut dyn Write,
) -> ExitCode {
    let mut items = changed_mutation_scope(root, base, ranges);
    if paired {
        let changed_files = changed_mutation_scope(root, base, false);
        let all_files = ratchet_core::workspace::list_workspace_files(root);
        items.extend(discover_paired_product_targets(
            root,
            &changed_files,
            &all_files,
            ranges,
        ));
        items.sort();
        items.dedup();
    }
    if !items.is_empty() {
        let _ = writeln!(stdout, "{}", items.join("\n"));
    }
    ExitCode::Ok
}

fn run_mutation_survivors_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "mutation-survivors");
    let (mut root_arg, mut tool, mut mutants, mut register, mut only) =
        (None, None, None, None, Vec::new());
    let (mut changed, mut ranges, mut paired, mut base, mut bb_prefs, mut min_bb, mut json) =
        (false, false, false, None, Vec::new(), None, false);
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--tool" => cur.val("--tool").map(|v| tool = Some(v.to_owned())),
            "--mutants" => cur.val("--mutants").map(|v| mutants = Some(v.to_owned())),
            "--register" => cur
                .val("--register")
                .map(|v| register = Some(PathBuf::from(v))),
            "--only" => {
                let items = cur.multi_until_flag(&[]);
                if items.is_empty() {
                    Err(format!(
                        "ratchet quality {}: --only requires a value",
                        cur.sub
                    ))
                } else {
                    only.extend(items);
                    Ok(())
                }
            }
            "--changed" => {
                changed = true;
                Ok(())
            }
            "--ranges" => {
                ranges = true;
                Ok(())
            }
            "--include-paired-tests" => {
                paired = true;
                Ok(())
            }
            "--base" => cur.val("--base").map(|v| base = Some(v.to_owned())),
            "--black-box-prefix" => cur
                .val("--black-box-prefix")
                .map(|v| bb_prefs.push(v.to_owned())),
            "--min-black-box-kill-rate" => cur
                .parse_val::<f64>("--min-black-box-kill-rate")
                .and_then(|r| {
                    (r.is_finite() && (0.0..=1.0).contains(&r))
                        .then(|| min_bb = Some(r))
                        .ok_or_else(|| {
                            String::from("--min-black-box-kill-rate must be in [0.0, 1.0]")
                        })
                }),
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
    if ranges && !changed {
        return usage_err(
            stderr,
            "ratchet quality mutation-survivors: --ranges requires --changed",
        );
    }
    let root = resolve_root(cwd, root_arg);
    if changed {
        return emit_changed_mutation_scope(&root, base.as_deref(), ranges, paired, stdout);
    }
    let (mutants_path, mutants_stdin) = match mutants.as_deref() {
        Some("-") => {
            let mut raw = String::new();
            let _ = stdin.read_to_string(&mut raw);
            (None, Some(raw))
        }
        Some(p) => (Some(PathBuf::from(p)), None),
        None => (None, None),
    };
    let report = evaluate_mutation_survivors(
        &root,
        &MutationSurvivorsOptions {
            tool,
            mutants_path,
            mutants_stdin,
            register_path: register,
            only,
            black_box_prefixes: bb_prefs,
            min_black_box_kill_rate: min_bb,
        },
    );
    emit_result(
        report.ok,
        &report.format_text(),
        &report.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_changed_tests_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "changed-tests");
    let (mut root_arg, mut base, mut suites, mut include_tier1, mut list_only, mut json) =
        (None, None, Vec::new(), false, false, false);
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--include-tier1" => {
                include_tier1 = true;
                Ok(())
            }
            "--list" => {
                list_only = true;
                Ok(())
            }
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| base = Some(v.to_owned())),
            "--json" => {
                json = true;
                Ok(())
            }
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            suite => {
                suites.push(suite.to_owned());
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let report = run_changed_tests(
        &resolve_root(cwd, root_arg),
        &ChangedTestsOptions {
            base,
            suites,
            include_tier1,
            list_only,
        },
    );
    emit_result(
        report.ok,
        &report.format_text(),
        &report.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_test_counts_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "test-counts");
    let (mut root_arg, mut base, mut head, mut base_count, mut reports, mut write_back, mut json) =
        (None, None, None, None, Vec::new(), false, false);
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| base = Some(v.to_owned())),
            "--head" => cur.parse_val::<i64>("--head").map(|n| head = Some(n)),
            "--base-count" => cur
                .parse_val::<i64>("--base-count")
                .map(|n| base_count = Some(n)),
            "--report" => cur.val("--report").map(|v| reports.push(PathBuf::from(v))),
            "--write" => {
                write_back = true;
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
    let report = evaluate_test_counts(
        &resolve_root(cwd, root_arg),
        &TestCountsOptions {
            head,
            base_count,
            reports,
            base,
            write_back,
        },
    );
    if json {
        let _ = writeln!(stdout, "{}", report.to_json());
    } else {
        let _ = writeln!(stdout, "{}", report.message);
    }
    match report.exit_code {
        0 => ExitCode::Ok,
        2 => ExitCode::Usage,
        _ => ExitCode::Error,
    }
}

fn run_test_stability_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let split = args.iter().position(|&a| a == "--").unwrap_or(args.len());
    let mut cur = ArgCursor::new(&args[..split], "test-stability");
    let (mut root_arg, mut base, mut runs, mut seeds, mut changed, mut suites) =
        (None, None, 3usize, Vec::new(), false, Vec::new());
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| base = Some(v.to_owned())),
            "--runs" => cur.parse_pos_usize("--runs").map(|n| runs = n),
            "--seed" => cur.parse_pos_usize("--seed").and_then(|s| {
                u32::try_from(s)
                    .map(|v| seeds.push(v))
                    .map_err(|_| String::from("--seed out of range"))
            }),
            "--changed" => {
                changed = true;
                Ok(())
            }
            "--suite" => cur.val("--suite").map(|v| suites.push(v.to_owned())),
            other => Err(cur.unexpected(other)),
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let command: Vec<String> = args
        .get(split + 1..)
        .unwrap_or(&[])
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if command.is_empty() || !command.iter().any(|t| t.contains("{seed}")) {
        return usage_err(
            stderr,
            "ratchet quality test-stability: provide -- <command with {seed}>",
        );
    }
    if !suites.is_empty() && !changed {
        return usage_err(
            stderr,
            "ratchet quality test-stability: --suite requires --changed",
        );
    }
    let report = run_test_stability(
        &resolve_root(cwd, root_arg),
        &TestStabilityOptions {
            runs,
            seeds,
            changed,
            suites,
            base,
            command,
        },
    );
    for l in &report.lines {
        let _ = writeln!(stdout, "{l}");
    }
    if report.exit_code == 0 {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_junit_slice_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "junit-slice");
    let (mut report, mut matches, mut allow_skipped, mut no_skipped, mut check_skipped) =
        (None, Vec::new(), false, false, false);
    let (mut prefixes, mut reasons, mut json) = (Vec::new(), Vec::new(), false);
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--report" => cur
                .val("--report")
                .map(|v| report = Some(resolve_path(cwd, v))),
            "--match" => cur.val("--match").map(|v| matches.push(v.to_owned())),
            "--allow-skipped" => {
                allow_skipped = true;
                Ok(())
            }
            "--no-skipped" => {
                no_skipped = true;
                Ok(())
            }
            "--check-skipped" => {
                check_skipped = true;
                Ok(())
            }
            "--allow-skipped-prefix" => cur
                .val("--allow-skipped-prefix")
                .map(|v| prefixes.push(v.to_owned())),
            "--allow-skipped-reason" => cur
                .val("--allow-skipped-reason")
                .map(|v| reasons.push(v.to_owned())),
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
    if allow_skipped && (no_skipped || check_skipped) {
        return usage_err(
            stderr,
            "ratchet quality junit-slice: conflicting skip flags",
        );
    }
    let Some(rpath) = report else {
        return usage_err(stderr, "ratchet quality junit-slice: --report is required");
    };
    let opts = JunitSliceOptions {
        report: rpath.clone(),
        matches,
        allow_skipped,
        check_skipped,
        allow_skipped_prefixes: prefixes,
        allow_skipped_reasons: reasons,
    };
    let res = evaluate_junit_slice(&opts);
    emit_result(
        res.ok,
        &res.format_text(&rpath, &opts),
        &res.to_json(),
        json,
        true,
        stdout,
        stderr,
    )
}

fn emit_high_assurance(
    findings: &[String],
    green_msg: &str,
    json: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let ok = findings.is_empty();
    let text = if ok {
        format!("high-assurance: green: {green_msg}\n")
    } else {
        let mut s = String::new();
        for f in findings {
            let _ = std::fmt::Write::write_fmt(&mut s, format_args!("high-assurance: red: {f}\n"));
        }
        s
    };
    let json_s = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(ok)),
        (
            String::from("findings"),
            JsonValue::Array(findings.iter().map(|f| JsonValue::Str(f.clone())).collect()),
        ),
    ])
    .to_json();
    emit_result(ok, &text, &json_s, json, true, stdout, stderr)
}

fn run_high_assurance_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some((&sub, rest)) = args.split_first() else {
        return usage_err(
            stderr,
            "ratchet quality high-assurance: missing subcommand (check-error-envelope|check-wire-compat|check-ssrf|check-bundle-budget)",
        );
    };
    let mut cur = ArgCursor::new(rest, sub);
    match sub {
        "check-error-envelope" => {
            let (mut samples, mut json) = (Vec::new(), false);
            while let Some(arg) = cur.next() {
                let res = match arg {
                    "--sample" => cur
                        .val("--sample")
                        .map(|v| samples.push(resolve_path(cwd, v))),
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
            let (checked, findings) = check_error_envelopes(&samples);
            emit_high_assurance(
                &findings,
                &format!("checked {checked} error envelope sample(s) with 0 leaks"),
                json,
                stdout,
                stderr,
            )
        }
        "check-wire-compat" => {
            let (
                mut root_arg,
                mut lifecycle,
                mut base_s,
                mut head_s,
                mut bv,
                mut hv,
                mut cmd,
                mut payload,
                mut json,
            ) = (None, None, None, None, None, None, None, None, false);
            while let Some(arg) = cur.next() {
                let res = match arg {
                    "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
                    "--lifecycle" => cur.val("--lifecycle").and_then(|v| {
                        if matches!(v, "draft" | "active" | "deployed") {
                            lifecycle = Some(v.to_owned());
                            Ok(())
                        } else {
                            Err(format!(
                                "ratchet quality check-wire-compat: invalid --lifecycle '{v}' (expected draft|active|deployed)"
                            ))
                        }
                    }),
                    "--base-schema" => cur
                        .val("--base-schema")
                        .map(|v| base_s = Some(resolve_path(cwd, v))),
                    "--head-schema" => cur
                        .val("--head-schema")
                        .map(|v| head_s = Some(resolve_path(cwd, v))),
                    "--base-version" => cur.val("--base-version").map(|v| bv = Some(v.to_owned())),
                    "--head-version" => cur.val("--head-version").map(|v| hv = Some(v.to_owned())),
                    "--reader-cmd" => cur.val("--reader-cmd").map(|v| cmd = Some(v.to_owned())),
                    "--payload" => cur
                        .val("--payload")
                        .map(|v| payload = Some(resolve_path(cwd, v))),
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
            let (Some(bs), Some(hs)) = (base_s, head_s) else {
                return usage_err(
                    stderr,
                    "ratchet quality high-assurance check-wire-compat: --base-schema and --head-schema required",
                );
            };
            let findings = check_wire_compat(
                &bs,
                &hs,
                &WireCompatOptions {
                    base_version: bv,
                    head_version: hv,
                    reader_cmd: cmd,
                    payload_path: payload,
                    lifecycle,
                    root: Some(resolve_root(cwd, root_arg)),
                },
            );
            emit_high_assurance(
                &findings,
                "wire schema and N-1 forward compatibility hold",
                json,
                stdout,
                stderr,
            )
        }
        "check-ssrf" | "check-ssrf-target" => {
            let (mut targets, mut tfile, mut schemes, mut json) =
                (Vec::new(), None, String::from("http,https"), false);
            while let Some(arg) = cur.next() {
                let res = match arg {
                    "--target" => cur.val("--target").map(|v| targets.push(v.to_owned())),
                    "--targets-file" => cur
                        .val("--targets-file")
                        .map(|v| tfile = Some(resolve_path(cwd, v))),
                    "--allow-schemes" => cur
                        .val("--allow-schemes")
                        .map(|v| v.clone_into(&mut schemes)),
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
            if let Some(tf) = tfile {
                match fs::read_to_string(&tf) {
                    Ok(c) => targets.extend(
                        c.lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(str::to_owned),
                    ),
                    Err(_) => {
                        return emit_high_assurance(
                            &[format!("missing targets file {}", tf.display())],
                            "",
                            json,
                            stdout,
                            stderr,
                        );
                    }
                }
            }
            let allowed: Vec<String> = schemes
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            let (checked, findings) = check_ssrf_targets(&targets, &allowed);
            emit_high_assurance(
                &findings,
                &format!("verified {checked} outbound target(s) against SSRF policy"),
                json,
                stdout,
                stderr,
            )
        }
        "check-bundle-budget" => {
            let (mut root_arg, mut budgets, mut cfg, mut total_max, mut json) =
                (None, Vec::new(), None, None, false);
            while let Some(arg) = cur.next() {
                let res = match arg {
                    "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
                    "--budget" => cur.val("--budget").map(|v| budgets.push(v.to_owned())),
                    "--config" => cur
                        .val("--config")
                        .map(|v| cfg = Some(resolve_path(cwd, v))),
                    "--total-max" => cur
                        .parse_val::<u64>("--total-max")
                        .map(|n| total_max = Some(n)),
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
            let (mut rules, mut errors) = (Vec::new(), Vec::new());
            if let Some(c) = cfg {
                let (cr, ct, ce) = load_bundle_budget_config(&c);
                rules.extend(cr);
                errors.extend(ce);
                total_max = total_max.or(ct);
            }
            for raw in &budgets {
                if let Some(p) = parse_budget_spec(raw) {
                    rules.push(p);
                } else {
                    errors.push(format!("invalid --budget '{raw}'; expected GLOB=MAX_BYTES"));
                }
            }
            if !errors.is_empty() {
                return emit_high_assurance(&errors, "", json, stdout, stderr);
            }
            let (total, findings) =
                check_bundle_budget(&resolve_root(cwd, root_arg), &rules, total_max);
            emit_high_assurance(
                &findings,
                &format!("bundles within budget ({total} bytes total)"),
                json,
                stdout,
                stderr,
            )
        }
        other => usage_err(
            stderr,
            &format!("ratchet quality high-assurance: unknown subcommand '{other}'"),
        ),
    }
}

fn run_anti_tautology_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let (sub, rest): (&str, &[&str]) = match args.split_first() {
        Some((&s @ ("check" | "oracle-independence" | "verify-oracle"), r)) => (s, r),
        Some(_) => ("check", args),
        None => {
            return usage_err(
                stderr,
                "ratchet quality anti-tautology: missing subcommand or paths",
            );
        }
    };
    let mut cur = ArgCursor::new(rest, sub);
    match sub {
        "check" => {
            let (mut paths, mut root_arg, mut base, mut reasons, mut json) =
                (Vec::new(), None, None, Vec::new(), false);
            while let Some(arg) = cur.next() {
                let res = match arg {
                    "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
                    "--base" => cur.val("--base").map(|v| base = Some(v.to_owned())),
                    "--allow-skip-reason" => cur
                        .val("--allow-skip-reason")
                        .map(|v| reasons.push(v.to_owned())),
                    "--json" => {
                        json = true;
                        Ok(())
                    }
                    other if other.starts_with('-') => Err(cur.unexpected(other)),
                    pos => {
                        paths.push(resolve_path(cwd, pos));
                        Ok(())
                    }
                };
                if let Err(m) = res {
                    return usage_err(stderr, &m);
                }
            }
            if paths.is_empty() {
                return usage_err(
                    stderr,
                    "ratchet quality anti-tautology: at least one path is required",
                );
            }
            let root = root_arg.map(|r| resolve_root(cwd, Some(r)));
            let rep =
                check_anti_tautology_paths(&paths, root.as_deref(), &reasons, base.as_deref());
            emit_result(
                rep.passed,
                &rep.format_text(),
                &rep.to_json(),
                json,
                false,
                stdout,
                stderr,
            )
        }
        "oracle-independence" => {
            let (mut oracle, mut imp, mut max_sim, mut shingle, mut json) = (
                None,
                None,
                DEFAULT_MAX_SIMILARITY,
                DEFAULT_SHINGLE_SIZE,
                false,
            );
            while let Some(arg) = cur.next() {
                let res = match arg {
                    "--oracle" => cur
                        .val("--oracle")
                        .map(|v| oracle = Some(resolve_path(cwd, v))),
                    "--impl" => cur.val("--impl").map(|v| imp = Some(resolve_path(cwd, v))),
                    "--max-similarity" => cur
                        .parse_val::<f64>("--max-similarity")
                        .map(|f| max_sim = f),
                    "--shingle-size" => cur
                        .parse_val::<usize>("--shingle-size")
                        .map(|n| shingle = n),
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
            let (Some(o), Some(ip)) = (oracle, imp) else {
                return usage_err(
                    stderr,
                    "ratchet quality anti-tautology oracle-independence: --oracle and --impl required",
                );
            };
            let res = check_oracle_independence(&o, &ip, max_sim, shingle);
            emit_result(
                res.passed,
                &res.format_text(),
                &res.to_json(),
                json,
                false,
                stdout,
                stderr,
            )
        }
        _ => {
            let (mut oracle, mut root_arg, mut json, mut cmd) = (None, None, false, Vec::new());
            while let Some(arg) = cur.next() {
                if arg == "--cmd" {
                    cmd = rest[cur.idx..].iter().map(|s| (*s).to_owned()).collect();
                    break;
                }
                let res = match arg {
                    "--oracle" => cur
                        .val("--oracle")
                        .map(|v| oracle = Some(resolve_path(cwd, v))),
                    "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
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
            let Some(o) = oracle.filter(|_| !cmd.is_empty()) else {
                return usage_err(
                    stderr,
                    "ratchet quality anti-tautology verify-oracle: --oracle and --cmd required",
                );
            };
            let res = verify_oracle(&o, &cmd, &resolve_root(cwd, root_arg));
            emit_result(
                res.passed,
                &res.format_text(),
                &res.to_json(),
                json,
                false,
                stdout,
                stderr,
            )
        }
    }
}

fn run_test_tamper_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "test-tamper");
    let (mut root_arg, mut base, mut head, mut fail, mut json) =
        (None, None, Some(String::from("HEAD")), false, false);
    while let Some(arg) = cur.next() {
        let res = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--base" => cur.val("--base").map(|v| base = Some(v.to_owned())),
            "--head" => cur.val("--head").map(|v| {
                head = if v.is_empty() {
                    None
                } else {
                    Some(v.to_owned())
                }
            }),
            "--fail" => {
                fail = true;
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
    let rep = detect_test_tamper(
        &resolve_root(cwd, root_arg),
        base.as_deref(),
        head.as_deref(),
    );
    let ok = !fail || rep.findings.is_empty();
    emit_result(
        ok,
        &rep.format_text(),
        &rep.to_json(),
        json,
        false,
        stdout,
        stderr,
    )
}

fn run_holdout_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some((&sub, rest)) = args.split_first() else {
        return usage_err(
            stderr,
            "ratchet quality holdout: missing subcommand (lock|verify|status|unlock|context)",
        );
    };
    let mut cur = ArgCursor::new(rest, sub);
    let (mut slug, mut paths, mut prove_red, mut expect, mut verdict, mut dispute) =
        (None, Vec::new(), None, None, None, None);
    let (mut ticket, mut glossary, mut adr_dir, mut interfaces, mut root_arg, mut json) =
        (None, None, None, Vec::new(), None, false);
    while let Some(arg) = cur.next() {
        let res = match arg {
            "--slug" => cur.val("--slug").map(|v| slug = Some(v.to_owned())),
            "--paths" => {
                paths.extend(cur.multi_until_flag(&[]));
                Ok(())
            }
            "--prove-red-cmd" => {
                prove_red = Some(cur.multi_until_flag(&[
                    "--slug",
                    "--paths",
                    "--expect",
                    "--verdict",
                    "--root",
                    "--json",
                ]));
                Ok(())
            }
            "--expect" => cur.val("--expect").map(|v| expect = Some(v.to_owned())),
            "--verdict" => cur.val("--verdict").map(|v| verdict = Some(v.to_owned())),
            "--dispute" => cur.val("--dispute").map(|v| dispute = Some(v.to_owned())),
            "--ticket" => cur.val("--ticket").map(|v| ticket = Some(v.to_owned())),
            "--glossary" => cur.val("--glossary").map(|v| glossary = Some(v.to_owned())),
            "--adr-dir" => cur.val("--adr-dir").map(|v| adr_dir = Some(v.to_owned())),
            "--interfaces" => {
                interfaces.extend(cur.multi_until_flag(&[]));
                Ok(())
            }
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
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
    let root = resolve_root(cwd, root_arg);
    let res = match sub {
        "lock" => {
            let Some(s) = slug else {
                return usage_err(stderr, "ratchet quality holdout lock: --slug is required");
            };
            holdout_lock(
                &root,
                &HoldoutLockOptions {
                    slug: s,
                    paths,
                    prove_red_cmd: prove_red,
                    expect,
                    verdict_path: verdict,
                },
            )
        }
        "verify" => holdout_verify(&root, slug.as_deref()),
        "status" => holdout_status(&root),
        "unlock" => {
            let Some(s) = slug else {
                return usage_err(stderr, "ratchet quality holdout unlock: --slug is required");
            };
            holdout_unlock(&root, &s, dispute.as_deref())
        }
        "context" => {
            let Some(t) = ticket else {
                return usage_err(
                    stderr,
                    "ratchet quality holdout context: --ticket is required",
                );
            };
            holdout_context(
                &root,
                &t,
                glossary.as_deref(),
                adr_dir.as_deref(),
                &interfaces,
            )
        }
        other => {
            return usage_err(
                stderr,
                &format!("ratchet quality holdout: unknown subcommand '{other}'"),
            );
        }
    };
    emit_result(
        res.exit_code == 0,
        &res.text,
        &res.json,
        json,
        true,
        stdout,
        stderr,
    )
}

fn run_universe_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "universe");
    let (mut root_arg, mut json) = (None, false);
    while let Some(arg) = cur.next() {
        let res = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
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
    let rep = audit_universe(&resolve_root(cwd, root_arg));
    let _ = emit_result(
        rep.exit_code == 0,
        &rep.format_text(),
        &rep.to_json(),
        json,
        true,
        stdout,
        stderr,
    );
    match rep.exit_code {
        0 => ExitCode::Ok,
        2 => ExitCode::Usage,
        _ => ExitCode::Error,
    }
}

fn run_adr_tripwires_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "adr-tripwires");
    let (mut root_arg, mut run_commands, mut loop_breaker, mut gate, mut json) =
        (None, false, false, None, false);
    while let Some(arg) = cur.next() {
        let res = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--run-commands" => {
                run_commands = true;
                Ok(())
            }
            "--check-loop-breaker" => {
                loop_breaker = true;
                Ok(())
            }
            "--gate" => cur.val("--gate").map(|v| gate = Some(v.to_owned())),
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
    let root = resolve_root(cwd, root_arg);
    if loop_breaker {
        let prompts = check_loop_breaker(&root, gate.as_deref());
        let json_s = JsonValue::Object(vec![
            (
                String::from("triggered"),
                JsonValue::Bool(!prompts.is_empty()),
            ),
            (
                String::from("prompts"),
                JsonValue::Array(
                    prompts
                        .iter()
                        .map(LoopBreakerPrompt::to_json_value)
                        .collect(),
                ),
            ),
        ])
        .to_json();
        return emit_result(
            prompts.is_empty(),
            &render_loop_breaker_text(&prompts),
            &json_s,
            json,
            false,
            stdout,
            stderr,
        );
    }
    let evals = evaluate_adr_tripwires(&root, run_commands);
    let ok = !evals
        .iter()
        .any(|e| e.status == "tripped" || e.status == "error");
    let json_s = JsonValue::Object(vec![
        (
            String::from("verdict"),
            JsonValue::Str(String::from(if ok { "green" } else { "red" })),
        ),
        (
            String::from("evaluations"),
            JsonValue::Array(
                evals
                    .iter()
                    .map(TripwireEvaluation::to_json_value)
                    .collect(),
            ),
        ),
    ])
    .to_json();
    emit_result(
        ok,
        &render_tripwire_evaluations_text(&evals),
        &json_s,
        json,
        false,
        stdout,
        stderr,
    )
}

fn resolve_until_stopped_arg(
    until_stopped: bool,
    stopping: Option<&str>,
    sending: Option<&str>,
    hold_within: Option<&str>,
) -> Result<Option<UntilStoppedConfig>, &'static str> {
    if !until_stopped {
        return Ok(None);
    }
    let Some(stopping) = stopping.filter(|s| !s.is_empty()) else {
        return Err(
            "ratchet quality load-smoke: --until-stopped needs RATCHET_STOPPING, RATCHET_SENDING and RATCHET_HOLD_WITHIN in seconds",
        );
    };
    let Some(sending) = sending.filter(|s| !s.is_empty()) else {
        return Err(
            "ratchet quality load-smoke: --until-stopped needs RATCHET_STOPPING, RATCHET_SENDING and RATCHET_HOLD_WITHIN in seconds",
        );
    };
    let Some(hold_within_secs) = hold_within
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
    else {
        return Err(
            "ratchet quality load-smoke: --until-stopped needs RATCHET_STOPPING, RATCHET_SENDING and RATCHET_HOLD_WITHIN in seconds",
        );
    };
    Ok(Some(UntilStoppedConfig {
        stopping: PathBuf::from(stopping),
        sending: PathBuf::from(sending),
        hold_within_secs,
    }))
}

fn run_load_smoke_cmd(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut cur = ArgCursor::new(args, "load-smoke");
    let (
        mut targets,
        mut ready_arg,
        mut health_only,
        mut until_stopped,
        mut concurrency,
        mut requests,
        mut seconds,
        mut min_requests,
        mut timeout,
        mut json,
    ) = (
        Vec::new(),
        None::<String>,
        false,
        false,
        8usize,
        None,
        5.0f64,
        None,
        5.0f64,
        false,
    );
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--url" => cur
                .val("--url")
                .and_then(parse_load_target)
                .map(|t| targets.push(t)),
            "--ready" => cur.val("--ready").map(|v| ready_arg = Some(v.to_owned())),
            "--health-only" => {
                health_only = true;
                Ok(())
            }
            "--until-stopped" => {
                until_stopped = true;
                Ok(())
            }
            "--concurrency" => cur
                .parse_pos_usize("--concurrency")
                .map(|n| concurrency = n),
            "--requests" => cur
                .parse_pos_usize("--requests")
                .map(|n| requests = Some(n)),
            "--seconds" => cur.parse_pos_f64("--seconds").map(|f| seconds = f),
            "--min-requests" => cur
                .parse_val::<usize>("--min-requests")
                .map(|n| min_requests = Some(n)),
            "--timeout" => cur.parse_pos_f64("--timeout").map(|f| timeout = f),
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
    let until_stopped_cfg = match resolve_until_stopped_arg(
        until_stopped,
        std::env::var("RATCHET_STOPPING").ok().as_deref(),
        std::env::var("RATCHET_SENDING").ok().as_deref(),
        std::env::var("RATCHET_HOLD_WITHIN").ok().as_deref(),
    ) {
        Ok(cfg) => cfg,
        Err(msg) => return usage_err(stderr, msg),
    };
    let ready_raw = ready_arg
        .or_else(|| std::env::var("RATCHET_READY").ok())
        .and_then(|v| (!v.trim().is_empty()).then_some(v));
    let ready = match ready_raw {
        Some(raw) => match parse_load_target(&raw) {
            Ok(t) => Some(t),
            Err(err) => {
                return usage_err(
                    stderr,
                    &format!("ratchet quality load-smoke: --ready: {err}"),
                );
            }
        },
        None => None,
    };
    let (resolved_targets, note) =
        match resolve_load_smoke_targets(targets, ready.as_ref(), health_only) {
            Ok(ok) => ok,
            Err((true, msg)) => return usage_err(stderr, &msg),
            Err((false, msg)) => {
                let _ = writeln!(stdout, "load-smoke: red: {msg}");
                return ExitCode::Error;
            }
        };
    if let Some(msg) = note
        && !json
    {
        let _ = writeln!(stdout, "{msg}");
    }
    let rep = run_load_smoke(&LoadSmokeOptions {
        targets: resolved_targets,
        concurrency,
        requests,
        seconds,
        min_requests: min_requests.or(requests).unwrap_or(20),
        timeout_secs: timeout,
        until_stopped: until_stopped_cfg,
    });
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
        ["coverage-groups", rest @ ..] => run_coverage_groups_cmd(rest, cwd, stdout, stderr),
        ["mutation-plan", rest @ ..] => run_mutation_plan_cmd(rest, cwd, stdin, stdout, stderr),
        ["mutation-survivors", rest @ ..] => {
            run_mutation_survivors_cmd(rest, cwd, stdin, stdout, stderr)
        }
        ["changed-tests", rest @ ..] => run_changed_tests_cmd(rest, cwd, stdout, stderr),
        ["test-counts", rest @ ..] => run_test_counts_cmd(rest, cwd, stdout, stderr),
        ["test-stability", rest @ ..] => run_test_stability_cmd(rest, cwd, stdout, stderr),
        ["junit-slice", rest @ ..] => run_junit_slice_cmd(rest, cwd, stdout, stderr),
        ["high-assurance", rest @ ..] => run_high_assurance_cmd(rest, cwd, stdout, stderr),
        ["anti-tautology", rest @ ..] => run_anti_tautology_cmd(rest, cwd, stdout, stderr),
        ["test-tamper", rest @ ..] => run_test_tamper_cmd(rest, cwd, stdout, stderr),
        ["holdout", rest @ ..] => run_holdout_cmd(rest, cwd, stdout, stderr),
        ["universe", rest @ ..] => run_universe_cmd(rest, cwd, stdout, stderr),
        ["adr-tripwires", rest @ ..] => run_adr_tripwires_cmd(rest, cwd, stdout, stderr),
        ["load-smoke", rest @ ..] => run_load_smoke_cmd(rest, stdout, stderr),
        ["parser-fuzz", rest @ ..] => run_parser_fuzz_cmd(rest, cwd, stdout, stderr),
        [other, ..] => usage_err(
            stderr,
            &format!("ratchet quality: unknown subcommand '{other}' (try --help)"),
        ),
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
            super::resolve_until_stopped_arg(false, None, None, None),
            Ok(None)
        );
        assert!(super::resolve_until_stopped_arg(true, None, None, None).is_err());
        assert!(super::resolve_until_stopped_arg(true, Some("a"), None, None).is_err());
        assert!(super::resolve_until_stopped_arg(true, Some("a"), Some("b"), Some("bad")).is_err());
        assert!(super::resolve_until_stopped_arg(true, Some("a"), Some("b"), Some("0")).is_err());
        assert!(
            super::resolve_until_stopped_arg(true, Some("a"), Some("b"), Some("1.5"))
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
}
