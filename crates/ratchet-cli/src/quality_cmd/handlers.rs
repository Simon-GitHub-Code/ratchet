use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::json::JsonValue;
use ratchet_core::quality_ops::{
    ChangedTestsOptions, CoverageOptions, DEFAULT_MAX_SIMILARITY, DEFAULT_SHINGLE_SIZE,
    HoldoutLockOptions, JunitSliceOptions, LoadSmokeOptions, LoopBreakerPrompt, MutationPlanFormat,
    MutationPlanOptions, MutationSurvivorsOptions, TestCountsOptions, TestStabilityOptions,
    TripwireEvaluation, UntilStoppedConfig, WireCompatOptions, audit_universe,
    changed_mutation_scope, check_anti_tautology_paths, check_bundle_budget, check_error_envelopes,
    check_loop_breaker, check_oracle_independence, check_ssrf_targets, check_wire_compat,
    detect_test_tamper, discover_paired_product_targets, evaluate_adr_tripwires,
    evaluate_coverage_groups, evaluate_junit_slice, evaluate_mutation_survivors,
    evaluate_test_counts, holdout_context, holdout_lock, holdout_status, holdout_unlock,
    holdout_verify, load_bundle_budget_config, load_mutation_weights, parse_budget_spec,
    parse_load_target, parse_shard_spec, parse_weight_spec, render_loop_breaker_text,
    render_tripwire_evaluations_text, resolve_load_smoke_targets, run_changed_tests,
    run_load_smoke, run_mutation_plan, run_test_stability, verify_oracle,
};

use super::{ArgCursor, emit_result, resolve_path, resolve_root, usage_err};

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
    let (
        mut root_arg,
        mut base,
        mut suites,
        mut include_tier1,
        mut list_only,
        mut check_coverage,
        mut max_unmapped,
        mut json,
    ) = (None, None, Vec::new(), false, false, false, None, false);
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
            "--check-coverage" => {
                check_coverage = true;
                Ok(())
            }
            "--max-unmapped" => cur.val("--max-unmapped").and_then(|v| {
                v.parse::<usize>()
                    .map(|n| max_unmapped = Some(n))
                    .map_err(|_| format!("invalid --max-unmapped '{v}'"))
            }),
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
            check_coverage,
            max_unmapped,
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

pub(super) fn resolve_until_stopped_arg(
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

pub(super) fn dispatch_handler(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Option<ExitCode> {
    let code = match args {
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
        _ => return None,
    };
    Some(code)
}
