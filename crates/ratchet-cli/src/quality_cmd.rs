use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::json::JsonValue;
use ratchet_core::quality_ops::{
    ChangedTestsOptions, CoverageOptions, DEFAULT_MAX_SIMILARITY, DEFAULT_SHINGLE_SIZE,
    HoldoutLockOptions, JunitSliceOptions, LoadSmokeOptions, LoopBreakerPrompt, MutationPlanFormat,
    MutationPlanOptions, MutationSurvivorsOptions, ParserFuzzMode, ParserFuzzOptions,
    TestCountsOptions, TestStabilityOptions, TripwireEvaluation, UntilStoppedConfig,
    WireCompatOptions, audit_universe, changed_mutation_scope, check_anti_tautology_paths,
    check_bundle_budget, check_error_envelopes, check_loop_breaker, check_oracle_independence,
    check_ssrf_targets, check_wire_compat, detect_test_tamper, evaluate_adr_tripwires,
    evaluate_coverage_groups, evaluate_junit_slice, evaluate_mutation_survivors,
    evaluate_test_counts, holdout_context, holdout_lock, holdout_status, holdout_unlock,
    holdout_verify, load_bundle_budget_config, load_mutation_weights, parse_budget_spec,
    parse_load_target, parse_shard_spec, parse_weight_spec, parser_fuzz_corpus,
    render_loop_breaker_text, render_tripwire_evaluations_text, resolve_load_smoke_targets,
    run_changed_tests, run_load_smoke, run_mutation_plan, run_parser_fuzz, run_test_stability,
    verify_oracle,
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

fn run_mutation_plan_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cur = ArgCursor::new(args, "mutation-plan");
    let (mut root_arg, mut input, mut includes, mut excludes, mut shard) =
        (None, None, Vec::new(), Vec::new(), (1usize, 1usize));
    let (mut weights_path, mut cli_weights, mut balance, mut format, mut items) = (
        None,
        Vec::new(),
        false,
        MutationPlanFormat::Lines,
        Vec::new(),
    );
    while let Some(arg) = cur.next() {
        let res: Result<(), String> = match arg {
            "--root" => cur.val("--root").map(|v| root_arg = Some(v)),
            "--input" => cur.val("--input").map(|v| input = Some(PathBuf::from(v))),
            "--glob" => cur.val("--glob").map(|v| includes.push(v.to_owned())),
            "--exclude" => cur.val("--exclude").map(|v| excludes.push(v.to_owned())),
            "--shard" => cur
                .val("--shard")
                .and_then(parse_shard_spec)
                .map(|s| shard = s),
            "--weights" => cur
                .val("--weights")
                .map(|v| weights_path = Some(PathBuf::from(v))),
            "--weight" => cur
                .val("--weight")
                .and_then(parse_weight_spec)
                .map(|p| cli_weights.push(p)),
            "--balance" => {
                balance = true;
                Ok(())
            }
            "--format" => cur.val("--format").and_then(|v| {
                format = match v {
                    "lines" => MutationPlanFormat::Lines,
                    "csv" => MutationPlanFormat::Csv,
                    "diff" => MutationPlanFormat::Diff,
                    _ => {
                        return Err(format!(
                            "ratchet quality mutation-plan: invalid --format '{v}'"
                        ));
                    }
                };
                Ok(())
            }),
            other if other.starts_with('-') => Err(cur.unexpected(other)),
            pos => {
                items.push(pos.to_owned());
                Ok(())
            }
        };
        if let Err(msg) = res {
            return usage_err(stderr, &msg);
        }
    }
    let root = resolve_root(cwd, root_arg);
    if items.is_empty() {
        if let Some(ip) = input {
            let Ok(text) = fs::read_to_string(resolve_path(&root, &ip.to_string_lossy())) else {
                let _ = writeln!(stderr, "ratchet quality mutation-plan: cannot read input");
                return ExitCode::Error;
            };
            items = text.lines().map(str::to_owned).collect();
        } else {
            let mut raw = String::new();
            let _ = stdin.read_to_string(&mut raw);
            items = raw.lines().map(str::to_owned).collect();
        }
    }
    let mut weights: BTreeMap<String, f64> = if let Some(wp) = weights_path {
        match load_mutation_weights(&resolve_path(&root, &wp.to_string_lossy())) {
            Ok(w) => w,
            Err(e) => {
                let _ = writeln!(stderr, "ratchet quality mutation-plan: {e}");
                return ExitCode::Error;
            }
        }
    } else {
        BTreeMap::new()
    };
    for (k, v) in cli_weights {
        weights.insert(k, v);
    }
    let rendered = run_mutation_plan(
        &root,
        &MutationPlanOptions {
            items,
            includes,
            excludes,
            shard_index: shard.0,
            shard_total: shard.1,
            weights,
            balance,
            format,
        },
    );
    let _ = write!(stdout, "{rendered}");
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
    let (mut changed, mut ranges, mut base, mut bb_prefs, mut min_bb, mut json) =
        (false, false, None, Vec::new(), None, false);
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
        let items = changed_mutation_scope(&root, base.as_deref(), ranges);
        if !items.is_empty() {
            let _ = writeln!(stdout, "{}", items.join("\n"));
        }
        return ExitCode::Ok;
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

#[allow(clippy::too_many_lines)]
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
            let (mut base_s, mut head_s, mut bv, mut hv, mut cmd, mut payload, mut json) =
                (None, None, None, None, None, None, false);
            while let Some(arg) = cur.next() {
                let res = match arg {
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

#[allow(clippy::too_many_lines)]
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

#[allow(clippy::too_many_lines)]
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

#[allow(clippy::too_many_lines)]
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
    #[allow(clippy::too_many_lines)]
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
}
