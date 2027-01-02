use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::ci_ops::{
    AlreadyProvenJudgeOptions, AlreadyProvenSelectOptions, BudgetOptions, CacheRestoreOptions,
    ChangedOptions, CiRunJobOptions, DEFAULT_HEADROOM, DEFAULT_MAX_AGE_SECS,
    DEFAULT_SIGNAL_AFTER_SECS, DeepState, ForgeLoopOptions, OverPolicy, PullSpec,
    RED_GATES_DEFAULT_LINES, ReportOptions, THRESHOLDS_PATH, WORK_HEADROOM, WithServiceOptions,
    asks_deep_start, build_deep_answer, evaluate_forge_ci, evaluate_forge_loop, evaluate_on_tip,
    format_deep_answer_json, format_forge_ci_report, format_red_gates, format_speaks,
    is_hex_commit, judge_already_proven, parse_service_url, record_already_proven, run_budget,
    run_cache_restore, run_changed_with_base, run_ci_job, run_shared_report_scoped,
    run_with_service, select_already_proven, shape_ci_jobs, validate_listen_spec,
};
use ratchet_core::pipeline::gate_cache::{
    GateCacheOptions, default_gate_cache_dir, run_gate_cache,
};

const fn map_exit(code: i32) -> ExitCode {
    match code {
        0 => ExitCode::Ok,
        2 => ExitCode::Usage,
        _ => ExitCode::Error,
    }
}

fn split_opt(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some((flag, val)) = arg.split_once('=')
    {
        return (flag, Some(val));
    }
    (arg, None)
}

fn take_opt<'a>(
    args: &[&'a str],
    i: &mut usize,
    inline: Option<&'a str>,
    flag: &str,
    cmd: &str,
    stderr: &mut dyn Write,
) -> Result<&'a str, ExitCode> {
    if let Some(val) = inline {
        *i += 1;
        return Ok(val);
    }
    if let Some(val) = args.get(*i + 1) {
        *i += 2;
        Ok(*val)
    } else {
        let _ = writeln!(stderr, "ratchet ci {cmd}: {flag} requires a value");
        Err(ExitCode::Usage)
    }
}

fn parse_val<T: std::str::FromStr>(
    raw: &str,
    flag: &str,
    cmd: &str,
    stderr: &mut dyn Write,
) -> Result<T, ExitCode> {
    raw.parse::<T>().map_err(|_| {
        let _ = writeln!(stderr, "ratchet ci {cmd}: invalid {flag} '{raw}'");
        ExitCode::Usage
    })
}

fn write_or_append_file(path: &Path, content: &str, append: bool) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    let res = if append {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| f.write_all(content.as_bytes()))
    } else {
        fs::write(path, content)
    };
    res.map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn read_all_stdin(stdin: &mut dyn Read) -> String {
    let mut buf = Vec::new();
    let _ = stdin.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn split_dash_dash<'a, 'b>(args: &'a [&'b str]) -> (&'a [&'b str], Option<Vec<String>>) {
    args.iter()
        .position(|&a| a == "--")
        .map_or((args, None), |pos| {
            (
                &args[..pos],
                Some(args[pos + 1..].iter().map(|s| (*s).to_owned()).collect()),
            )
        })
}

fn run_jobs_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut deep = false;
    let mut output: Option<PathBuf> = None;
    let mut run_name: Option<String> = None;
    let mut runner = String::from("just");
    let mut jobs: Option<usize> = None;
    let mut report: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--deep" if inline.is_none() => {
                deep = true;
                i += 1;
                Ok(())
            }
            "--previous-deep" => {
                take_opt(args, &mut i, inline, flag, "jobs", stderr).and_then(|v| {
                    if matches!(v, "green" | "red" | "none") {
                        Ok(())
                    } else {
                        let _ = writeln!(
                            stderr,
                            "ratchet ci jobs: --previous-deep must be green, red, or none"
                        );
                        Err(ExitCode::Usage)
                    }
                })
            }
            "--root" => take_opt(args, &mut i, inline, flag, "jobs", stderr)
                .map(|v| root = PathBuf::from(v)),
            "--output" => take_opt(args, &mut i, inline, flag, "jobs", stderr)
                .map(|v| output = Some(PathBuf::from(v))),
            "--run" => take_opt(args, &mut i, inline, flag, "jobs", stderr)
                .map(|v| run_name = Some(v.to_owned())),
            "--runner" => take_opt(args, &mut i, inline, flag, "jobs", stderr)
                .map(|v| v.clone_into(&mut runner)),
            "--report" => take_opt(args, &mut i, inline, flag, "jobs", stderr)
                .map(|v| report = Some(PathBuf::from(v))),
            "--jobs" => take_opt(args, &mut i, inline, flag, "jobs", stderr)
                .and_then(|v| parse_val(v, flag, "jobs", stderr))
                .map(|n| jobs = Some(n)),
            other => {
                let _ = writeln!(stderr, "ratchet ci jobs: unexpected argument '{other}'");
                Err(ExitCode::Usage)
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    if output.is_some() && run_name.is_some() {
        let _ = writeln!(
            stderr,
            "ratchet ci jobs: --output and --run are mutually exclusive"
        );
        return ExitCode::Usage;
    }
    if let Some(name) = run_name {
        return match run_ci_job(&CiRunJobOptions {
            root,
            name,
            deep,
            runner,
            jobs,
            report,
        }) {
            Ok(outcome) => {
                let _ = write!(stdout, "{}", outcome.stdout);
                map_exit(outcome.exit_code)
            }
            Err(err) => {
                let _ = writeln!(stdout, "{err}");
                ExitCode::Usage
            }
        };
    }
    let shape = match shape_ci_jobs(&root, deep) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stdout, "{err}");
            return ExitCode::Error;
        }
    };
    for notice in &shape.notices {
        let _ = writeln!(stdout, "{notice}");
    }
    let rendered = shape.to_github_output();
    if let Some(out_path) = output.filter(|p| p != Path::new("-")) {
        if let Err(err) = write_or_append_file(&out_path, &rendered, true) {
            let _ = writeln!(stderr, "ratchet ci jobs: {err}");
            return ExitCode::Error;
        }
    } else {
        let _ = write!(stdout, "{rendered}");
    }
    ExitCode::Ok
}

fn parse_over_policy(val: &str, stderr: &mut dyn Write) -> Result<OverPolicy, ExitCode> {
    match val {
        "block" | "fail" => Ok(OverPolicy::Block),
        "report" => Ok(OverPolicy::Report),
        _ => {
            let _ = writeln!(stderr, "ratchet ci budget: invalid --over '{val}'");
            Err(ExitCode::Usage)
        }
    }
}

fn parse_budget_options(
    args: &[&str],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> Result<BudgetOptions, ExitCode> {
    let (flag_args, command) = split_dash_dash(args);
    let mut root = cwd.to_path_buf();
    let mut key: Option<String> = None;
    let mut file = PathBuf::from(THRESHOLDS_PATH);
    let mut report: Option<PathBuf> = None;
    let mut tier: Option<String> = None;
    let mut over = OverPolicy::Block;
    let mut work: Vec<String> = Vec::new();
    let mut set_flag = false;
    let mut set_headroom: Option<f64> = None;
    let mut i = 0;
    while i < flag_args.len() {
        let (flag, inline) = split_opt(flag_args[i]);
        match flag {
            "--root" => {
                root = PathBuf::from(take_opt(flag_args, &mut i, inline, flag, "budget", stderr)?);
            }
            "--file" => {
                file = PathBuf::from(take_opt(flag_args, &mut i, inline, flag, "budget", stderr)?);
            }
            "--report" => {
                report = Some(PathBuf::from(take_opt(
                    flag_args, &mut i, inline, flag, "budget", stderr,
                )?));
            }
            "--tier" => {
                tier =
                    Some(take_opt(flag_args, &mut i, inline, flag, "budget", stderr)?.to_owned());
            }
            "--work" => {
                work.push(take_opt(flag_args, &mut i, inline, flag, "budget", stderr)?.to_owned());
            }
            "--over" => {
                let val = take_opt(flag_args, &mut i, inline, flag, "budget", stderr)?;
                over = parse_over_policy(val, stderr)?;
            }
            "--set" => {
                set_flag = true;
                if let Some(raw) = inline {
                    set_headroom = Some(parse_val(raw, flag, "budget", stderr)?);
                    i += 1;
                } else if let Some(next) = flag_args.get(i + 1)
                    && let Ok(h) = next.parse::<f64>()
                {
                    set_headroom = Some(h);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            other if !other.starts_with('-') && key.is_none() => {
                key = Some(other.to_owned());
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet ci budget: unexpected argument '{other}'");
                return Err(ExitCode::Usage);
            }
        }
    }
    let Some(key) = key else {
        let _ = writeln!(stderr, "ratchet ci budget: missing <key>");
        return Err(ExitCode::Usage);
    };
    let default_hr = if work.is_empty() {
        DEFAULT_HEADROOM
    } else {
        WORK_HEADROOM
    };
    let resolved_headroom = set_flag.then_some(set_headroom.unwrap_or(default_hr));
    if command.is_none() && resolved_headroom.is_none() {
        let _ = writeln!(
            stderr,
            "ratchet ci budget: the command to time follows '--'"
        );
        return Err(ExitCode::Usage);
    }
    Ok(BudgetOptions {
        root,
        key,
        file,
        report,
        tier,
        over,
        work,
        set_headroom: resolved_headroom,
        command,
    })
}

fn run_budget_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let opts = match parse_budget_options(args, cwd, stderr) {
        Ok(o) => o,
        Err(code) => return code,
    };
    match run_budget(&opts, stdout) {
        Ok(res) => {
            for line in res.lines {
                let _ = writeln!(stdout, "{line}");
            }
            map_exit(res.exit_code)
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet ci budget: {err}");
            ExitCode::Error
        }
    }
}

fn run_forge_runs_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        [] => {
            let _ = writeln!(stdout, "{}", crate::help::usage("ci forge-runs"));
            ExitCode::Ok
        }
        ["tier1", rest @ ..] => run_forge_tip(rest, false, cwd, stdin, stdout, stderr),
        ["deep", rest @ ..] => run_forge_tip(rest, true, cwd, stdin, stdout, stderr),
        ["speaks", rest @ ..] => run_forge_speaks(rest, cwd, stdin, stdout, stderr),
        ["ci", rest @ ..] => run_forge_ci(rest, stdin, stdout, stderr),
        ["loop", rest @ ..] => run_forge_loop(rest, cwd, stdin, stdout, stderr),
        [other, ..] => {
            let _ = writeln!(
                stderr,
                "ratchet ci forge-runs: unknown subcommand '{other}'"
            );
            ExitCode::Usage
        }
    }
}

fn run_forge_tip(
    args: &[&str],
    deep: bool,
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let sub = if deep {
        "forge-runs deep"
    } else {
        "forge-runs tier1"
    };
    let mut root = cwd.to_path_buf();
    let mut tip: Option<String> = None;
    let mut repository: Option<String> = None;
    let mut answer: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> =
            match flag {
                "--root" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| root = PathBuf::from(v)),
                "--tip" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| tip = Some(v.to_owned())),
                "--repository" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| repository = Some(v.to_owned())),
                "--answer" if deep => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| answer = Some(PathBuf::from(v))),
                other => {
                    let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                    Err(ExitCode::Usage)
                }
            };
        if let Err(code) = res {
            return code;
        }
    }
    let (Some(tip), Some(repository)) = (tip, repository) else {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: --tip and --repository are required"
        );
        return ExitCode::Usage;
    };
    let input = read_all_stdin(stdin);
    if let Some(answer_path) = answer {
        let (line, deep_answer) = build_deep_answer(&input, &root, &tip, &repository, &[]);
        if let Err(err) =
            write_or_append_file(&answer_path, &format_deep_answer_json(&deep_answer), false)
        {
            let _ = writeln!(stderr, "ratchet ci {sub}: {err}");
            return ExitCode::Error;
        }
        if asks_deep_start(&line, &deep_answer) {
            let _ = writeln!(stdout, "start");
        }
        return ExitCode::Ok;
    }
    let _ = writeln!(
        stdout,
        "{}",
        evaluate_on_tip(&input, &root, &tip, &repository, deep)
    );
    ExitCode::Ok
}

fn run_forge_speaks(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let sub = "forge-runs speaks";
    let mut root = cwd.to_path_buf();
    let mut tip: Option<String> = None;
    let mut repository: Option<String> = None;
    let mut commit: Option<String> = None;
    let mut state: Option<DeepState> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--root" => {
                take_opt(args, &mut i, inline, flag, sub, stderr).map(|v| root = PathBuf::from(v))
            }
            "--tip" => {
                take_opt(args, &mut i, inline, flag, sub, stderr).map(|v| tip = Some(v.to_owned()))
            }
            "--repository" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .map(|v| repository = Some(v.to_owned())),
            "--commit" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .map(|v| commit = Some(v.to_owned())),
            "--state" => take_opt(args, &mut i, inline, flag, sub, stderr).and_then(|v| match v {
                "green" => {
                    state = Some(DeepState::Green);
                    Ok(())
                }
                "red" => {
                    state = Some(DeepState::Red);
                    Ok(())
                }
                _ => {
                    let _ = writeln!(stderr, "ratchet ci {sub}: --state must be green or red");
                    Err(ExitCode::Usage)
                }
            }),
            other => {
                let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                Err(ExitCode::Usage)
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    let (Some(tip), Some(repository), Some(commit), Some(state)) = (tip, repository, commit, state)
    else {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: --tip, --repository, --commit, and --state are required"
        );
        return ExitCode::Usage;
    };
    if !is_hex_commit(&commit) {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: argument --commit: '{commit}' is not a full commit name"
        );
        return ExitCode::Usage;
    }
    let input = read_all_stdin(stdin);
    let (line, answer) = build_deep_answer(
        &input,
        &root,
        &tip,
        &repository,
        std::slice::from_ref(&commit),
    );
    let _ = write!(stdout, "{}", format_speaks(&line, &answer, &commit, state));
    ExitCode::Ok
}

struct ForgeCiArgs {
    pulls_path: PathBuf,
    events_path: PathBuf,
    pull: PullSpec,
    report: Option<PathBuf>,
}

fn parse_forge_ci_args(args: &[&str], stderr: &mut dyn Write) -> Result<ForgeCiArgs, ExitCode> {
    let sub = "forge-runs ci";
    let mut pulls_path: Option<PathBuf> = None;
    let mut events_path: Option<PathBuf> = None;
    let mut number: Option<i64> = None;
    let mut sha: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut base: Option<String> = None;
    let mut repository: Option<String> = None;
    let mut report: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        match flag {
            "--pulls" => {
                pulls_path = Some(PathBuf::from(take_opt(
                    args, &mut i, inline, flag, sub, stderr,
                )?));
            }
            "--events" => {
                events_path = Some(PathBuf::from(take_opt(
                    args, &mut i, inline, flag, sub, stderr,
                )?));
            }
            "--number" => {
                number = Some(parse_val(
                    take_opt(args, &mut i, inline, flag, sub, stderr)?,
                    flag,
                    sub,
                    stderr,
                )?);
            }
            "--sha" => sha = Some(take_opt(args, &mut i, inline, flag, sub, stderr)?.to_owned()),
            "--branch" => {
                branch = Some(take_opt(args, &mut i, inline, flag, sub, stderr)?.to_owned());
            }
            "--base" => base = Some(take_opt(args, &mut i, inline, flag, sub, stderr)?.to_owned()),
            "--repository" => {
                repository = Some(take_opt(args, &mut i, inline, flag, sub, stderr)?.to_owned());
            }
            "--report" => {
                report = Some(PathBuf::from(take_opt(
                    args, &mut i, inline, flag, sub, stderr,
                )?));
            }
            other => {
                let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                return Err(ExitCode::Usage);
            }
        }
    }
    let (
        Some(pulls_path),
        Some(events_path),
        Some(number),
        Some(sha),
        Some(branch),
        Some(base),
        Some(repository),
    ) = (
        pulls_path,
        events_path,
        number,
        sha,
        branch,
        base,
        repository,
    )
    else {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: --pulls, --events, --number, --sha, --branch, --base, and --repository are required"
        );
        return Err(ExitCode::Usage);
    };
    Ok(ForgeCiArgs {
        pulls_path,
        events_path,
        pull: PullSpec {
            number,
            sha,
            branch,
            base,
            repository,
        },
        report,
    })
}

fn run_forge_ci(
    args: &[&str],
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let parsed = match parse_forge_ci_args(args, stderr) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let runs_text = read_all_stdin(stdin);
    let pulls_text = fs::read_to_string(&parsed.pulls_path).ok();
    let events_text = fs::read_to_string(&parsed.events_path).ok();
    let found = evaluate_forge_ci(
        &parsed.pull,
        &runs_text,
        pulls_text.as_deref(),
        events_text.as_deref(),
    );
    let _ = writeln!(
        stdout,
        "{}",
        found.first().map_or("green", |d| d.text.as_str())
    );
    if let Some(rep_path) = parsed.report {
        let _ = fs::remove_file(&rep_path);
        let owners: Vec<_> = found.iter().filter(|d| d.owner).cloned().collect();
        if !owners.is_empty() {
            let _ = fs::write(&rep_path, format_forge_ci_report(&parsed.pull, &owners));
        }
    }
    if found.is_empty() {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_forge_loop(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let sub = "forge-runs loop";
    let mut root = cwd.to_path_buf();
    let mut workflow: Option<PathBuf> = None;
    let mut jobs_path: Option<PathBuf> = None;
    let mut jobs_status = 0_i32;
    let mut artifacts: Option<PathBuf> = None;
    let mut place: Option<String> = None;
    let mut report: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--root" => {
                take_opt(args, &mut i, inline, flag, sub, stderr).map(|v| root = PathBuf::from(v))
            }
            "--workflow" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .map(|v| workflow = Some(PathBuf::from(v))),
            "--jobs" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .map(|v| jobs_path = Some(PathBuf::from(v))),
            "--jobs-status" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .and_then(|v| parse_val(v, flag, sub, stderr))
                .map(|n| jobs_status = n),
            "--artifacts" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .map(|v| artifacts = Some(PathBuf::from(v))),
            "--report" => take_opt(args, &mut i, inline, flag, sub, stderr)
                .map(|v| report = Some(PathBuf::from(v))),
            "--place" => take_opt(args, &mut i, inline, flag, sub, stderr).and_then(|v| {
                if matches!(v, "pull-request" | "default-branch") {
                    place = Some(v.to_owned());
                    Ok(())
                } else {
                    let _ = writeln!(
                        stderr,
                        "ratchet ci {sub}: --place must be pull-request or default-branch"
                    );
                    Err(ExitCode::Usage)
                }
            }),
            other => {
                let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                Err(ExitCode::Usage)
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    let (Some(workflow), Some(place)) = (workflow, place) else {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: --workflow and --place are required"
        );
        return ExitCode::Usage;
    };
    let jobs_text = jobs_path.as_ref().map_or_else(
        || Some(read_all_stdin(stdin)),
        |p| fs::read_to_string(p).ok(),
    );
    let outcome = evaluate_forge_loop(
        &ForgeLoopOptions {
            root,
            workflow,
            jobs_status,
            artifacts,
            place,
            report,
        },
        jobs_text.as_deref(),
    );
    for line in outcome.lines {
        let _ = writeln!(stdout, "{line}");
    }
    map_exit(outcome.exit_code)
}

fn run_already_proven_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        [] => {
            let _ = writeln!(stdout, "{}", crate::help::usage("ci already-proven"));
            ExitCode::Ok
        }
        ["record", rest @ ..] => run_proven_record(rest, cwd, stderr),
        ["select", rest @ ..] => run_proven_select(rest, cwd, stdin, stdout, stderr),
        ["judge", rest @ ..] => run_proven_judge(rest, cwd, stdout, stderr),
        [other, ..] => {
            let _ = writeln!(
                stderr,
                "ratchet ci already-proven: unknown subcommand '{other}'"
            );
            ExitCode::Usage
        }
    }
}

fn run_proven_record(args: &[&str], cwd: &Path, stderr: &mut dyn Write) -> ExitCode {
    let sub = "already-proven record";
    let mut root = cwd.to_path_buf();
    let mut out: Option<PathBuf> = None;
    let mut head: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> =
            match flag {
                "--root" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| root = PathBuf::from(v)),
                "--out" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| out = Some(PathBuf::from(v))),
                "--head" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| head = Some(v.to_owned())),
                other => {
                    let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                    Err(ExitCode::Usage)
                }
            };
        if let Err(code) = res {
            return code;
        }
    }
    let Some(out) = out else {
        let _ = writeln!(stderr, "ratchet ci {sub}: --out is required");
        return ExitCode::Usage;
    };
    record_already_proven(&root, &out, head.as_deref());
    ExitCode::Ok
}

fn run_proven_select(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let sub = "already-proven select";
    let mut root = cwd.to_path_buf();
    let mut repository: Option<String> = None;
    let mut base_branch: Option<String> = None;
    let mut attempt: Option<String> = None;
    let mut max_age = DEFAULT_MAX_AGE_SECS;
    let mut now: Option<String> = None;
    let mut runs_path: Option<PathBuf> = None;
    let mut head: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> =
            match flag {
                "--root" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| root = PathBuf::from(v)),
                "--repository" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| repository = Some(v.to_owned())),
                "--base-branch" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| base_branch = Some(v.to_owned())),
                "--attempt" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| attempt = Some(v.to_owned())),
                "--now" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| now = Some(v.to_owned())),
                "--runs" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| runs_path = Some(PathBuf::from(v))),
                "--head" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| head = Some(v.to_owned())),
                "--output" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| output = Some(PathBuf::from(v))),
                "--max-age" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .and_then(|v| parse_val(v, flag, sub, stderr))
                    .map(|v| max_age = v),
                other => {
                    let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                    Err(ExitCode::Usage)
                }
            };
        if let Err(code) = res {
            return code;
        }
    }
    let (Some(repository), Some(base_branch), Some(attempt)) = (repository, base_branch, attempt)
    else {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: --repository, --base-branch, and --attempt are required"
        );
        return ExitCode::Usage;
    };
    let runs_text = runs_path.as_ref().map_or_else(
        || Some(read_all_stdin(stdin)),
        |p| fs::read_to_string(p).ok(),
    );
    let line = select_already_proven(
        &AlreadyProvenSelectOptions {
            root,
            repository,
            base_branch,
            attempt,
            max_age,
            now,
            head,
            output,
        },
        runs_text.as_deref(),
    );
    let _ = writeln!(stdout, "{line}");
    ExitCode::Ok
}

fn run_proven_judge(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let sub = "already-proven judge";
    let mut root = cwd.to_path_buf();
    let mut repository: Option<String> = None;
    let mut attempt: Option<String> = None;
    let mut run_path: Option<PathBuf> = None;
    let mut proven_path: Option<PathBuf> = None;
    let mut timings_dir: Option<PathBuf> = None;
    let mut head: Option<String> = None;
    let mut max_age = DEFAULT_MAX_AGE_SECS;
    let mut now: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> =
            match flag {
                "--root" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| root = PathBuf::from(v)),
                "--repository" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| repository = Some(v.to_owned())),
                "--attempt" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| attempt = Some(v.to_owned())),
                "--run" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| run_path = Some(PathBuf::from(v))),
                "--proven" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| proven_path = Some(PathBuf::from(v))),
                "--timings" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| timings_dir = Some(PathBuf::from(v))),
                "--head" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| head = Some(v.to_owned())),
                "--now" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| now = Some(v.to_owned())),
                "--output" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .map(|v| output = Some(PathBuf::from(v))),
                "--max-age" => take_opt(args, &mut i, inline, flag, sub, stderr)
                    .and_then(|v| parse_val(v, flag, sub, stderr))
                    .map(|v| max_age = v),
                other => {
                    let _ = writeln!(stderr, "ratchet ci {sub}: unexpected argument '{other}'");
                    Err(ExitCode::Usage)
                }
            };
        if let Err(code) = res {
            return code;
        }
    }
    let (Some(repository), Some(attempt), Some(run_path), Some(proven_path), Some(timings_dir)) =
        (repository, attempt, run_path, proven_path, timings_dir)
    else {
        let _ = writeln!(
            stderr,
            "ratchet ci {sub}: --repository, --attempt, --run, --proven, and --timings are required"
        );
        return ExitCode::Usage;
    };
    let line = judge_already_proven(&AlreadyProvenJudgeOptions {
        root,
        repository,
        attempt,
        run_path,
        proven_path,
        timings_dir,
        head,
        max_age,
        now,
        output,
    });
    let _ = writeln!(stdout, "{line}");
    ExitCode::Ok
}

fn run_cache_restore_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let (flag_args, after_sep) = split_dash_dash(args);
    let mut root = cwd.to_path_buf();
    let mut report: Option<PathBuf> = None;
    let mut hit: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut i = 0;
    while i < flag_args.len() {
        let (flag, inline) = split_opt(flag_args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--root" => take_opt(flag_args, &mut i, inline, flag, "cache-restore", stderr)
                .map(|v| root = PathBuf::from(v)),
            "--report" => take_opt(flag_args, &mut i, inline, flag, "cache-restore", stderr)
                .map(|v| report = Some(PathBuf::from(v))),
            "--hit" => take_opt(flag_args, &mut i, inline, flag, "cache-restore", stderr)
                .map(|v| hit = Some(v.to_owned())),
            other if other.starts_with('-') => {
                let _ = writeln!(
                    stderr,
                    "ratchet ci cache-restore: unexpected option '{other}'"
                );
                Err(ExitCode::Usage)
            }
            other => {
                paths.push(other.to_owned());
                i += 1;
                Ok(())
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    if let Some(extra) = after_sep {
        paths.extend(extra);
    }
    let outcome = run_cache_restore(&CacheRestoreOptions {
        root,
        report,
        hit,
        paths,
    });
    let _ = writeln!(stdout, "{}", outcome.line);
    ExitCode::Ok
}

fn run_report_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut name: Option<String> = None;
    let mut reader: Option<String> = None;
    let mut produce: Option<String> = None;
    let mut path: Option<String> = None;
    let mut scope_paths: Vec<String> = Vec::new();
    let mut reuse_tree = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--root" => take_opt(args, &mut i, inline, flag, "report", stderr)
                .map(|v| root = PathBuf::from(v)),
            "--reader" => take_opt(args, &mut i, inline, flag, "report", stderr)
                .map(|v| reader = Some(v.to_owned())),
            "--produce" => take_opt(args, &mut i, inline, flag, "report", stderr)
                .map(|v| produce = Some(v.to_owned())),
            "--path" => take_opt(args, &mut i, inline, flag, "report", stderr)
                .map(|v| path = Some(v.to_owned())),
            "--reuse-tree" if inline.is_none() => {
                reuse_tree = true;
                i += 1;
                Ok(())
            }
            "--input" | "--paths" => {
                take_opt(args, &mut i, inline, flag, "report", stderr).map(|v| {
                    for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        scope_paths.push(item.to_owned());
                    }
                })
            }
            other if !other.starts_with('-') && name.is_none() => {
                name = Some(other.to_owned());
                i += 1;
                Ok(())
            }
            other => {
                let _ = writeln!(stderr, "ratchet ci report: unexpected argument '{other}'");
                Err(ExitCode::Usage)
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    let Some(name) = name else {
        let _ = writeln!(stderr, "ratchet ci report: missing <name>");
        return ExitCode::Usage;
    };
    let outcome = run_shared_report_scoped(
        &ReportOptions {
            root,
            name,
            reader,
            produce,
            path,
            reuse_tree,
        },
        &scope_paths,
    );
    let _ = write!(stdout, "{}", outcome.stdout);
    let _ = write!(stderr, "{}", outcome.stderr);
    map_exit(outcome.exit_code)
}

fn run_red_gates_cmd(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut logfile: Option<PathBuf> = None;
    let mut lines = RED_GATES_DEFAULT_LINES;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--lines" => take_opt(args, &mut i, inline, flag, "red-gates", stderr)
                .and_then(|v| parse_val::<usize>(v, flag, "red-gates", stderr))
                .and_then(|n| {
                    if n < 1 {
                        let _ = writeln!(stderr, "ratchet ci red-gates: --lines is at least 1");
                        Err(ExitCode::Usage)
                    } else {
                        lines = n;
                        Ok(())
                    }
                }),
            other if !other.starts_with('-') && logfile.is_none() => {
                logfile = Some(PathBuf::from(other));
                i += 1;
                Ok(())
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet ci red-gates: unexpected argument '{other}'"
                );
                Err(ExitCode::Usage)
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    let Some(path) = logfile else {
        let _ = writeln!(stderr, "ratchet ci red-gates: missing <logfile>");
        return ExitCode::Usage;
    };
    let text = fs::read_to_string(&path).unwrap_or_default();
    match format_red_gates(&text, lines) {
        Some(answer) => {
            let _ = writeln!(stdout, "{answer}");
            ExitCode::Ok
        }
        None => ExitCode::Error,
    }
}

fn run_changed_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let (flag_args, command) = split_dash_dash(args);
    let mut root = cwd.to_path_buf();
    let mut base: Option<String> = None;
    let mut i = 0;
    while i < flag_args.len() {
        let (flag, inline) = split_opt(flag_args[i]);
        match flag {
            "--root" => {
                let Ok(val) = take_opt(flag_args, &mut i, inline, flag, "changed", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
            }
            "--base" => {
                let Ok(val) = take_opt(flag_args, &mut i, inline, flag, "changed", stderr) else {
                    return ExitCode::Usage;
                };
                base = Some(val.to_owned());
            }
            other => {
                let _ = writeln!(stderr, "ratchet ci changed: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let command = command.unwrap_or_default();
    if command.is_empty() {
        let _ = writeln!(stderr, "ratchet ci changed: no command: name it after '--'");
        return ExitCode::Usage;
    }
    let outcome = run_changed_with_base(&ChangedOptions { root, command }, base.as_deref());
    if let Some(msg) = outcome.message {
        let _ = writeln!(stdout, "{msg}");
    }
    map_exit(outcome.exit_code)
}

fn parse_with_service_opts(
    args: &[&str],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> Result<WithServiceOptions, ExitCode> {
    let (flag_args, command) = split_dash_dash(args);
    let command = command.unwrap_or_default();
    let mut root = cwd.to_path_buf();
    let mut boot: Option<String> = None;
    let mut ready: Option<String> = None;
    let mut timeout_secs = 30.0_f64;
    let mut env_pairs: Vec<(String, String)> = Vec::new();
    let mut refuses: Vec<String> = Vec::new();
    let mut graceful_secs: Option<f64> = None;
    let mut signal_after_secs = DEFAULT_SIGNAL_AFTER_SECS;
    let mut loopback_only = false;
    let mut listens: Vec<String> = Vec::new();
    let mut i = 0;
    while i < flag_args.len() {
        let (flag, inline) = split_opt(flag_args[i]);
        match flag {
            "--root" => {
                root = PathBuf::from(take_opt(
                    flag_args,
                    &mut i,
                    inline,
                    flag,
                    "with-service",
                    stderr,
                )?);
            }
            "--boot" => {
                boot = Some(
                    take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?.to_owned(),
                );
            }
            "--ready" => {
                ready = Some(
                    take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?.to_owned(),
                );
            }
            "--timeout" => {
                timeout_secs = parse_val(
                    take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?,
                    flag,
                    "with-service",
                    stderr,
                )?;
            }
            "--env" => {
                let val = take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?;
                let Some((k, v)) = val.split_once('=').filter(|(k, _)| !k.is_empty()) else {
                    let _ = writeln!(stderr, "ratchet ci with-service: '{val}' is not KEY=VALUE");
                    return Err(ExitCode::Usage);
                };
                env_pairs.push((k.to_owned(), v.to_owned()));
            }
            "--refuses" => {
                let val = take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?;
                if val.is_empty() || val.starts_with('=') {
                    let _ = writeln!(
                        stderr,
                        "ratchet ci with-service: --refuses needs a setting name (NAME or NAME=VALUE)"
                    );
                    return Err(ExitCode::Usage);
                }
                refuses.push(val.to_owned());
            }
            "--graceful" => {
                let val: f64 = parse_val(
                    take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?,
                    flag,
                    "with-service",
                    stderr,
                )?;
                if !val.is_finite() || val <= 0.0 {
                    let _ = writeln!(
                        stderr,
                        "ratchet ci with-service: --graceful must be positive"
                    );
                    return Err(ExitCode::Usage);
                }
                graceful_secs = Some(val);
            }
            "--signal-after" => {
                let val: f64 = parse_val(
                    take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?,
                    flag,
                    "with-service",
                    stderr,
                )?;
                if !val.is_finite() || val <= 0.0 {
                    let _ = writeln!(
                        stderr,
                        "ratchet ci with-service: --signal-after must be positive"
                    );
                    return Err(ExitCode::Usage);
                }
                signal_after_secs = val;
            }
            "--loopback-only" => {
                loopback_only = true;
                i += 1;
            }
            "--listens" => {
                let val = take_opt(flag_args, &mut i, inline, flag, "with-service", stderr)?;
                let mut count = 0usize;
                for tok in val.split_whitespace() {
                    if let Err(err) = validate_listen_spec(tok) {
                        let _ = writeln!(stderr, "ratchet ci with-service: {err}");
                        return Err(ExitCode::Usage);
                    }
                    listens.push(tok.to_owned());
                    count += 1;
                }
                if count == 0 {
                    let _ = writeln!(
                        stderr,
                        "ratchet ci with-service: --listens requires at least one address"
                    );
                    return Err(ExitCode::Usage);
                }
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet ci with-service: unexpected argument '{other}'"
                );
                return Err(ExitCode::Usage);
            }
        }
    }
    let (boot, ready) =
        validate_service_flags(boot, ready, &refuses, graceful_secs, &command, stderr)?;
    Ok(WithServiceOptions {
        root,
        boot,
        ready,
        timeout_secs,
        env_pairs,
        refuses,
        graceful_secs,
        signal_after_secs,
        loopback_only,
        listens,
        command,
    })
}

fn validate_service_flags(
    boot: Option<String>,
    ready: Option<String>,
    refuses: &[String],
    graceful_secs: Option<f64>,
    command: &[String],
    stderr: &mut dyn Write,
) -> Result<(String, String), ExitCode> {
    let (Some(boot), Some(ready)) = (boot, ready) else {
        let _ = writeln!(
            stderr,
            "ratchet ci with-service: --boot and --ready are required"
        );
        return Err(ExitCode::Usage);
    };
    if ready.contains("{host}") {
        let _ = writeln!(
            stderr,
            "ratchet ci with-service: --ready cannot hold {{host}}, which stands for the ready URL's host"
        );
        return Err(ExitCode::Usage);
    }
    if let Err(err) = parse_service_url(&ready.replace("{port}", "80")) {
        let _ = writeln!(stderr, "ratchet ci with-service: {err}");
        return Err(ExitCode::Usage);
    }
    if !refuses.is_empty() && (!command.is_empty() || graceful_secs.is_some()) {
        let _ = writeln!(
            stderr,
            "ratchet ci with-service: --refuses boots with a setting missing or invalid and runs no command"
        );
        return Err(ExitCode::Usage);
    }
    Ok((boot, ready))
}

fn run_with_service_cmd(args: &[&str], cwd: &Path, stderr: &mut dyn Write) -> ExitCode {
    let opts = match parse_with_service_opts(args, cwd, stderr) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let outcome = run_with_service(&opts);
    for problem in &outcome.problems {
        let _ = writeln!(stderr, "with_service: {problem}");
    }
    map_exit(outcome.exit_code)
}

fn run_gate_cache_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let (flag_args, command) = split_dash_dash(args);
    let mut root = cwd.to_path_buf();
    let mut key: Option<String> = None;
    let mut cache_dir_opt: Option<PathBuf> = None;
    let mut report_opt: Option<PathBuf> = None;
    let mut inputs = Vec::new();
    let mut env_vars = Vec::new();
    let mut version_cmds = Vec::new();
    let mut tools = Vec::new();
    let mut required_outputs = Vec::new();
    let mut write_ok: Option<PathBuf> = None;
    let mut verdict_shadow = false;
    let mut i = 0;
    while i < flag_args.len() {
        let (flag, inline) = split_opt(flag_args[i]);
        let res: Result<(), ExitCode> = match flag {
            "--key" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| key = Some(v.to_owned())),
            "--root" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| root = PathBuf::from(v)),
            "--cache-dir" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| cache_dir_opt = Some(PathBuf::from(v))),
            "--report" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| report_opt = Some(PathBuf::from(v))),
            "--input" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| inputs.push(v.to_owned())),
            "--env" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| env_vars.push(v.to_owned())),
            "--version-cmd" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| version_cmds.push(v.to_owned())),
            "--tool" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| tools.push(v.to_owned())),
            "--required-output" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| required_outputs.push(PathBuf::from(v))),
            "--write-ok" => take_opt(flag_args, &mut i, inline, flag, "gate-cache", stderr)
                .map(|v| write_ok = Some(PathBuf::from(v))),
            "--verdict-shadow" => {
                verdict_shadow = true;
                i += 1;
                Ok(())
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet ci gate-cache: unexpected argument '{other}'"
                );
                Err(ExitCode::Usage)
            }
        };
        if let Err(code) = res {
            return code;
        }
    }
    let Some(key) = key else {
        let _ = writeln!(stderr, "ratchet ci gate-cache: --key is required");
        return ExitCode::Usage;
    };
    let command = command.unwrap_or_default();
    if command.is_empty() {
        let _ = writeln!(
            stderr,
            "ratchet ci gate-cache: no command: give the command after '--'"
        );
        return ExitCode::Usage;
    }
    let cache_dir = match cache_dir_opt {
        Some(p) if p.is_absolute() => p,
        Some(p) => root.join(p),
        None => default_gate_cache_dir(&root),
    };
    let report = report_opt.map(|p| if p.is_absolute() { p } else { root.join(p) });
    let code = run_gate_cache(
        &GateCacheOptions {
            root,
            cache_dir,
            key,
            inputs,
            env_vars,
            version_cmds,
            tools,
            required_outputs,
            write_ok,
            report,
            command,
            verdict_shadow,
        },
        stdout,
        stderr,
    );
    map_exit(code)
}

fn run_plan_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut opts = ratchet_core::ci_plan::CiPlanOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        let parse_u64 = |val: &str, name: &str, err: &mut dyn Write| -> Result<u64, ExitCode> {
            val.parse::<u64>().map_err(|_| {
                let _ = writeln!(err, "ratchet ci plan: invalid {name} '{val}'");
                ExitCode::Usage
            })
        };
        let parse_usize = |val: &str, name: &str, err: &mut dyn Write| -> Result<usize, ExitCode> {
            val.parse::<usize>().map_err(|_| {
                let _ = writeln!(err, "ratchet ci plan: invalid {name} '{val}'");
                ExitCode::Usage
            })
        };
        match flag {
            "--root" => match take_opt(args, &mut i, inline, "--root", "plan", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--base" => match take_opt(args, &mut i, inline, "--base", "plan", stderr) {
                Ok(v) => opts.base = Some(v.to_owned()),
                Err(c) => return c,
            },
            "--head" => match take_opt(args, &mut i, inline, "--head", "plan", stderr) {
                Ok(v) => opts.head = Some(v.to_owned()),
                Err(c) => return c,
            },
            "--target-seconds" => {
                match take_opt(args, &mut i, inline, "--target-seconds", "plan", stderr)
                    .and_then(|v| parse_u64(v, "--target-seconds", stderr))
                {
                    Ok(n) => opts.target_seconds = n,
                    Err(c) => return c,
                }
            }
            "--max-shards" => {
                match take_opt(args, &mut i, inline, "--max-shards", "plan", stderr)
                    .and_then(|v| parse_usize(v, "--max-shards", stderr))
                {
                    Ok(n) => opts.max_shards = n,
                    Err(c) => return c,
                }
            }
            "--mutation-max-shards" => {
                match take_opt(
                    args,
                    &mut i,
                    inline,
                    "--mutation-max-shards",
                    "plan",
                    stderr,
                )
                .and_then(|v| parse_usize(v, "--mutation-max-shards", stderr))
                {
                    Ok(n) => opts.mutation_max_shards = n,
                    Err(c) => return c,
                }
            }
            "--bite-max-shards" => {
                match take_opt(args, &mut i, inline, "--bite-max-shards", "plan", stderr)
                    .and_then(|v| parse_usize(v, "--bite-max-shards", stderr))
                {
                    Ok(n) => opts.bite_max_shards = n,
                    Err(c) => return c,
                }
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet ci plan: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let report = ratchet_core::ci_plan::plan_ci(&root, &opts);
    let rendered = if json_mode {
        report.to_json()
    } else {
        report.format_text()
    };
    let _ = writeln!(stdout, "{rendered}");
    ExitCode::Ok
}

fn run_schedule_gate_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut sha: Option<String> = None;
    let mut runs_path: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(args[i]);
        match flag {
            "--sha" => match take_opt(args, &mut i, inline, "--sha", "schedule-gate", stderr) {
                Ok(v) => sha = Some(v.to_owned()),
                Err(c) => return c,
            },
            "--runs" => match take_opt(args, &mut i, inline, "--runs", "schedule-gate", stderr) {
                Ok(v) => runs_path = Some(cwd.join(v)),
                Err(c) => return c,
            },
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet ci schedule-gate: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(target_sha) = sha else {
        let _ = writeln!(stderr, "ratchet ci schedule-gate: --sha is required");
        return ExitCode::Usage;
    };
    let raw = if let Some(path) = runs_path {
        match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet ci schedule-gate: {err}");
                return ExitCode::Error;
            }
        }
    } else {
        let mut buf = String::new();
        let _ = stdin.read_to_string(&mut buf);
        buf
    };
    match ratchet_core::ci_plan::evaluate_schedule_gate(&target_sha, &raw) {
        Ok(report) => {
            let out = if json_mode {
                report.to_json()
            } else {
                report.format_text()
            };
            let _ = write!(stdout, "{out}");
            if json_mode {
                let _ = writeln!(stdout);
            }
            if report.fail_fast {
                ExitCode::Error
            } else {
                ExitCode::Ok
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet ci schedule-gate: {err}");
            ExitCode::Error
        }
    }
}

pub fn run_ci_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        [] => {
            let _ = writeln!(stdout, "{}", crate::help::usage("ci"));
            ExitCode::Ok
        }
        ["jobs", rest @ ..] => run_jobs_cmd(rest, cwd, stdout, stderr),
        ["budget", rest @ ..] => run_budget_cmd(rest, cwd, stdout, stderr),
        ["forge-runs", rest @ ..] => run_forge_runs_cmd(rest, cwd, stdin, stdout, stderr),
        ["already-proven", rest @ ..] => run_already_proven_cmd(rest, cwd, stdin, stdout, stderr),
        ["cache-restore", rest @ ..] => run_cache_restore_cmd(rest, cwd, stdout, stderr),
        ["gate-cache", rest @ ..] => run_gate_cache_cmd(rest, cwd, stdout, stderr),
        ["report", rest @ ..] => run_report_cmd(rest, cwd, stdout, stderr),
        ["red-gates", rest @ ..] => run_red_gates_cmd(rest, stdout, stderr),
        ["changed", rest @ ..] => run_changed_cmd(rest, cwd, stdout, stderr),
        ["plan", rest @ ..] => run_plan_cmd(rest, cwd, stdout, stderr),
        ["schedule-gate", rest @ ..] => run_schedule_gate_cmd(rest, cwd, stdin, stdout, stderr),
        ["with-service", rest @ ..] => run_with_service_cmd(rest, cwd, stderr),
        [other, ..] => {
            let _ = writeln!(
                stderr,
                "ratchet ci: unknown subcommand '{other}' (try 'ratchet ci --help')"
            );
            ExitCode::Usage
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static CLI_TMP: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = CLI_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-ci-cmd-{label}-{}-{seq}",
            std::process::id()
        ));
        assert!(fs::create_dir_all(&dir).is_ok());
        dir
    }

    fn write_ok(path: &Path, content: &str) {
        let _ = path.parent().map(fs::create_dir_all);
        assert!(fs::write(path, content).is_ok());
    }

    fn run_ci(args: &[&str], cwd: &Path, stdin_data: &str) -> (ExitCode, String, String) {
        let mut stdin = Cursor::new(stdin_data.as_bytes());
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_ci_command(args, cwd, &mut stdin, &mut stdout, &mut stderr);
        (
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )
    }

    fn git_ok(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        out.ok()
            .map(|o| {
                assert!(o.status.success());
                String::from_utf8_lossy(&o.stdout).trim().to_owned()
            })
            .unwrap_or_default()
    }

    #[test]
    fn ci_help_and_dispatch_errors() {
        let cwd = Path::new(".");
        let (code, out, err) = run_ci(&[], cwd, "");
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("Usage: ratchet ci <subcommand>"));
        assert!(out.contains("\n  with-service --boot <cmd>"));
        assert_eq!(err, "");
        assert_eq!(run_ci(&["nope"], cwd, "").0, ExitCode::Usage);
        let (fcode, fout, _) = run_ci(&["forge-runs"], cwd, "");
        assert_eq!(fcode, ExitCode::Ok);
        assert!(fout.contains("\n  speaks [--repository <owner/name>]"));
        let (pcode, pout, _) = run_ci(&["already-proven"], cwd, "");
        assert_eq!(pcode, ExitCode::Ok);
        assert!(pout.contains("\n  judge [--repository <owner/name>]"));
        assert_eq!(run_ci(&["forge-runs", "bad"], cwd, "").0, ExitCode::Usage);
        assert_eq!(
            run_ci(&["already-proven", "bad"], cwd, "").0,
            ExitCode::Usage
        );
    }

    #[test]
    fn cli_jobs_all_paths() {
        let dir = temp_dir("jobs");
        let d_s = dir.to_string_lossy().into_owned();
        assert_eq!(
            run_ci(&["jobs", "--root", &d_s], &dir, "").0,
            ExitCode::Error
        );
        write_ok(
            &dir.join("docs/process/binding.md"),
            "## Gates\n| Gate | Tool |\n| --- | --- |\n| `idle` | `later: wait` |\n## Speed\n- Shards: 2\n",
        );
        write_ok(
            &dir.join("justfile"),
            "tier1_gates := \"lint test idle\"\ntier1_sharded := \"test\"\ntier1_jobs := \"test rest\"\ntier2_gates := \"audit\"\ntier2_sharded := \"\"\nidle:\n    @echo 'later: wait'\n",
        );
        let out_s = dir.join("sub/gh.out").to_string_lossy().into_owned();
        let (c1, o1, _) = run_ci(&["jobs", &format!("--output={out_s}")], &dir, "");
        assert_eq!(c1, ExitCode::Ok);
        assert!(o1.contains("ci_jobs: no runner"));
        assert_eq!(
            run_ci(
                &[
                    "jobs",
                    "--deep",
                    "--previous-deep",
                    "green",
                    "--output",
                    "-"
                ],
                &dir,
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            run_ci(&["jobs", "--previous-deep", "bogus"], &dir, "").0,
            ExitCode::Usage
        );
        assert_eq!(
            run_ci(&["jobs", "--output", &d_s], &dir, "").0,
            ExitCode::Error
        );
        assert_eq!(
            run_ci(
                &[
                    "jobs", "--run", "rest", "--runner", "echo", "--jobs", "1", "--report",
                    "r.jsonl"
                ],
                &dir,
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            run_ci(&["jobs", "--run", "missing"], &dir, "").0,
            ExitCode::Usage
        );
        assert_eq!(
            run_ci(&["jobs", "--output", "a", "--run", "b"], &dir, "").0,
            ExitCode::Usage
        );
        assert_eq!(
            run_ci(&["jobs", "--jobs", "bad"], &dir, "").0,
            ExitCode::Usage
        );
        assert_eq!(run_ci(&["jobs", "--root"], &dir, "").0, ExitCode::Usage);
        assert_eq!(run_ci(&["jobs", "--bogus"], &dir, "").0, ExitCode::Usage);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_budget_cache_red_gates_and_report_all_paths() {
        let dir = temp_dir("bcrr");
        let d_s = dir.to_string_lossy().into_owned();
        let cases: &[(&[&str], ExitCode)] = &[
            (&["budget"], ExitCode::Usage),
            (&["budget", "k"], ExitCode::Usage),
            (&["budget", "k", "--over", "bad"], ExitCode::Usage),
            (&["budget", "k", "--set=bad"], ExitCode::Usage),
            (&["budget", "k", "--report"], ExitCode::Usage),
            (&["budget", "k", "--"], ExitCode::Usage),
            (&["budget", "k", "--bogus"], ExitCode::Usage),
            (
                &[
                    "budget", "k", "--root", &d_s, "--file", "q.toml", "--tier", "tier1", "--work",
                    "w", "--report", "t.jsonl", "--over", "report", "--set", "1.5", "--", "echo",
                    "hi",
                ],
                ExitCode::Ok,
            ),
            (
                &["budget", "k", "--over", "fail", "--set", "--", "echo", "hi"],
                ExitCode::Ok,
            ),
            (
                &["budget", "k", "--set=1.25", "--", "/nonexistent_bin_xyz"],
                ExitCode::Error,
            ),
        ];
        for &(argv, expected) in cases {
            assert_eq!(run_ci(argv, &dir, "").0, expected);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_cache_red_gates_and_report_all_paths() {
        let dir = temp_dir("crr");
        let d_s = dir.to_string_lossy().into_owned();
        write_ok(&dir.join("c.dat"), "1234");
        assert_eq!(
            run_ci(
                &[
                    "cache-restore",
                    "--root",
                    &d_s,
                    "--report",
                    "t.jsonl",
                    "--hit",
                    "true",
                    "c.dat",
                    "--",
                    "c.dat"
                ],
                &dir,
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            run_ci(&["cache-restore", "--bad"], &dir, "").0,
            ExitCode::Usage
        );
        let log = dir.join("g.log");
        let log_s = log.to_string_lossy().into_owned();
        write_ok(&log, "==> a <==\nerr\nparallel: a: red (exit 1) in 0.1s\n");
        assert_eq!(
            run_ci(&["red-gates", &log_s, "--lines", "5"], &dir, "").0,
            ExitCode::Ok
        );
        assert_eq!(
            run_ci(&["red-gates", &log_s, "--lines", "0"], &dir, "").0,
            ExitCode::Usage
        );
        assert_eq!(run_ci(&["red-gates"], &dir, "").0, ExitCode::Usage);
        assert_eq!(
            run_ci(&["red-gates", &log_s, "--bad"], &dir, "").0,
            ExitCode::Usage
        );
        write_ok(&log, "");
        assert_eq!(run_ci(&["red-gates", &log_s], &dir, "").0, ExitCode::Error);
        assert_eq!(
            run_ci(
                &[
                    "report",
                    "demo",
                    "--root",
                    &d_s,
                    "--reader",
                    "r",
                    "--produce",
                    "sh -c 'echo ok > r.txt'",
                    "--path",
                    "r.txt",
                    "--reuse-tree",
                    "--input",
                    "src/**"
                ],
                &dir,
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(run_ci(&["report"], &dir, "").0, ExitCode::Usage);
        assert_eq!(
            run_ci(&["report", "demo", "--bad"], &dir, "").0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_forge_runs_tip_and_speaks() {
        let dir = temp_dir("fts");
        let d_s = dir.to_string_lossy().into_owned();
        let _ = git_ok(&dir, &["init", "-b", "main"]);
        write_ok(&dir.join("a.txt"), "1\n");
        let _ = git_ok(&dir, &["add", "."]);
        let _ = git_ok(&dir, &["commit", "-m", "init"]);
        let sha = git_ok(&dir, &["rev-parse", "HEAD"]);
        let ans_s = dir.join("sub/ans.json").to_string_lossy().into_owned();
        let empty = r#"{"total_count":0,"workflow_runs":[]}"#;
        let cases: &[(&[&str], &str, ExitCode)] = &[
            (
                &[
                    "forge-runs",
                    "tier1",
                    "--root",
                    &d_s,
                    "--tip",
                    "HEAD",
                    "--repository",
                    "o/r",
                ],
                empty,
                ExitCode::Ok,
            ),
            (
                &[
                    "forge-runs",
                    "deep",
                    "--root",
                    &d_s,
                    "--tip",
                    "HEAD",
                    "--repository",
                    "o/r",
                    "--answer",
                    &ans_s,
                ],
                empty,
                ExitCode::Ok,
            ),
            (
                &[
                    "forge-runs",
                    "deep",
                    "--tip",
                    "HEAD",
                    "--repository",
                    "o/r",
                    "--answer",
                    &d_s,
                ],
                empty,
                ExitCode::Error,
            ),
            (&["forge-runs", "tier1"], "", ExitCode::Usage),
            (&["forge-runs", "tier1", "--bad"], "", ExitCode::Usage),
            (
                &[
                    "forge-runs",
                    "speaks",
                    "--root",
                    &d_s,
                    "--tip",
                    "HEAD",
                    "--repository",
                    "o/r",
                    "--commit",
                    &sha,
                    "--state",
                    "green",
                ],
                empty,
                ExitCode::Ok,
            ),
            (
                &[
                    "forge-runs",
                    "speaks",
                    "--tip",
                    "HEAD",
                    "--repository",
                    "o/r",
                    "--commit",
                    &sha,
                    "--state",
                    "red",
                ],
                empty,
                ExitCode::Ok,
            ),
            (
                &[
                    "forge-runs",
                    "speaks",
                    "--tip",
                    "HEAD",
                    "--repository",
                    "o/r",
                    "--commit",
                    "bad",
                    "--state",
                    "red",
                ],
                "",
                ExitCode::Usage,
            ),
            (
                &["forge-runs", "speaks", "--state", "blue"],
                "",
                ExitCode::Usage,
            ),
            (&["forge-runs", "speaks"], "", ExitCode::Usage),
            (&["forge-runs", "speaks", "--bad"], "", ExitCode::Usage),
        ];
        for &(argv, input, expected) in cases {
            assert_eq!(run_ci(argv, &dir, input).0, expected);
        }
        let mut out_top = Vec::new();
        let mut err_top = Vec::new();
        assert_eq!(
            crate::run(
                &[String::from("ci"), String::from("--help")],
                &mut out_top,
                &mut err_top,
            ),
            ExitCode::Ok
        );
        assert!(write_or_append_file(Path::new(""), "x", false).is_err());
        let green_tip = format!(
            r#"{{"total_count":1,"workflow_runs":[{{"id":1,"name":"deep","head_repository":{{"full_name":"o/r"}},"event":"push","status":"completed","conclusion":"success","head_sha":"{sha}","created_at":"2026-04-15T10:00:00Z"}}]}}"#
        );
        let ans_hold = dir.join("deep_hold.json");
        let ans_hold_s = ans_hold.to_string_lossy().into_owned();
        let (code_deep_hold, out_deep_hold, _) = run_ci(
            &[
                "forge-runs",
                "deep",
                "--tip",
                "HEAD",
                "--repository",
                "o/r",
                "--answer",
                &ans_hold_s,
            ],
            &dir,
            &green_tip,
        );
        assert_eq!(code_deep_hold, ExitCode::Ok);
        assert_eq!(out_deep_hold, "");
        let d_str = dir.to_string_lossy().into_owned();
        assert_eq!(
            run_ci(&["cache-restore", "--root", &d_str], &dir, "").0,
            ExitCode::Ok
        );
        write_ok(&dir.join("docs/process/binding.md"), "# Binding\n");
        let _ = git_ok(&dir, &["add", "."]);
        let _ = git_ok(&dir, &["commit", "-m", "binding"]);
        let _ = git_ok(&dir, &["checkout", "-b", "feat/chg"]);
        write_ok(&dir.join("c2.txt"), "2\n");
        let _ = git_ok(&dir, &["add", "."]);
        let _ = git_ok(&dir, &["commit", "-m", "c2"]);
        assert_eq!(
            run_ci(&["changed", "--root", &d_str, "--", "true"], &dir, "").0,
            ExitCode::Ok
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_forge_runs_ci_and_loop() {
        let dir = temp_dir("fcl");
        let d_s = dir.to_string_lossy().into_owned();
        let _ = git_ok(&dir, &["init", "-b", "main"]);
        write_ok(&dir.join("a.txt"), "1\n");
        let _ = git_ok(&dir, &["add", "."]);
        let _ = git_ok(&dir, &["commit", "-m", "init"]);
        let sha = git_ok(&dir, &["rev-parse", "HEAD"]);
        let pulls_p = dir.join("pulls.json");
        let events_p = dir.join("events.json");
        let rep_p = dir.join("rep.md");
        write_ok(
            &pulls_p,
            &format!(
                r#"[{{"number":1,"state":"open","head":{{"ref":"b","sha":"{sha}","repo":{{"full_name":"o/r"}}}},"base":{{"ref":"main"}}}}]"#
            ),
        );
        write_ok(&events_p, r#"[{"event":"base_ref_changed"}]"#);
        let ps = pulls_p.to_string_lossy().into_owned();
        let es = events_p.to_string_lossy().into_owned();
        let rs = rep_p.to_string_lossy().into_owned();
        let ci_runs = format!(
            r#"{{"total_count":1,"workflow_runs":[{{"id":1,"event":"pull_request","path":".github/workflows/ci.yml","status":"completed","conclusion":"success","head_sha":"{sha}","head_branch":"b","created_at":"2026-04-15T10:00:00Z","head_repository":{{"full_name":"o/r"}},"pull_requests":[{{"number":1,"base":{{"ref":"main"}}}}]}}]}}"#
        );
        let ci_argv = [
            "forge-runs",
            "ci",
            "--pulls",
            &ps,
            "--events",
            &es,
            "--number",
            "1",
            "--sha",
            &sha,
            "--branch",
            "b",
            "--base",
            "main",
            "--repository",
            "o/r",
            "--report",
            &rs,
        ];
        assert_eq!(run_ci(&ci_argv, &dir, &ci_runs).0, ExitCode::Error);
        write_ok(&events_p, "[]");
        assert_eq!(run_ci(&ci_argv, &dir, &ci_runs).0, ExitCode::Ok);
        let wf_s = dir.join("ci.yml").to_string_lossy().into_owned();
        write_ok(
            Path::new(&wf_s),
            "jobs:\n  t:\n    runs-on: ubuntu-latest\n",
        );
        let jobs_s = dir.join("jobs.json").to_string_lossy().into_owned();
        write_ok(Path::new(&jobs_s), r#"{"total_count":1,"jobs":[]}"#);
        let cases: &[(&[&str], &str, ExitCode)] = &[
            (&["forge-runs", "ci"], "", ExitCode::Usage),
            (&["forge-runs", "ci", "--pulls"], "", ExitCode::Usage),
            (&["forge-runs", "ci", "--events"], "", ExitCode::Usage),
            (
                &["forge-runs", "ci", "--number", "bad"],
                "",
                ExitCode::Usage,
            ),
            (&["forge-runs", "ci", "--report"], "", ExitCode::Usage),
            (&["forge-runs", "ci", "--bad"], "", ExitCode::Usage),
            (
                &[
                    "forge-runs",
                    "ci",
                    "--pulls",
                    &ps,
                    "--events",
                    &es,
                    "--number",
                    "1",
                    "--sha",
                    &sha,
                    "--branch",
                    "b",
                    "--base",
                    "main",
                    "--repository",
                    "o/r",
                ],
                &ci_runs,
                ExitCode::Ok,
            ),
            (
                &[
                    "forge-runs",
                    "loop",
                    "--root",
                    &d_s,
                    "--workflow",
                    &wf_s,
                    "--jobs",
                    &jobs_s,
                    "--jobs-status",
                    "0",
                    "--artifacts",
                    &d_s,
                    "--place",
                    "default-branch",
                    "--report",
                    "l.jsonl",
                ],
                "",
                ExitCode::Ok,
            ),
            (
                &[
                    "forge-runs",
                    "loop",
                    "--workflow",
                    &wf_s,
                    "--place",
                    "pull-request",
                ],
                "{}",
                ExitCode::Ok,
            ),
            (
                &["forge-runs", "loop", "--place", "bad"],
                "",
                ExitCode::Usage,
            ),
            (&["forge-runs", "loop"], "", ExitCode::Usage),
            (&["forge-runs", "loop", "--bad"], "", ExitCode::Usage),
        ];
        for &(argv, input, expected) in cases {
            assert_eq!(run_ci(argv, &dir, input).0, expected);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_already_proven_changed_and_with_service() {
        let dir = temp_dir("apcw");
        let d_s = dir.to_string_lossy().into_owned();
        let _ = git_ok(&dir, &["init", "-b", "main"]);
        write_ok(&dir.join("a.txt"), "1\n");
        let _ = git_ok(&dir, &["add", "."]);
        let _ = git_ok(&dir, &["commit", "-m", "init"]);
        let sha = git_ok(&dir, &["rev-parse", "HEAD"]);
        let jobs_s = dir.join("jobs.json").to_string_lossy().into_owned();
        write_ok(Path::new(&jobs_s), r#"{"total_count":1,"jobs":[]}"#);
        let ans_s = dir.join("sub/ans.json").to_string_lossy().into_owned();
        let prov_s = dir.join("prov.json").to_string_lossy().into_owned();
        let cases: &[(&[&str], &str, ExitCode)] = &[
            (
                &[
                    "already-proven",
                    "record",
                    "--root",
                    &d_s,
                    "--out",
                    &prov_s,
                    "--head",
                    &sha,
                ],
                "",
                ExitCode::Ok,
            ),
            (&["already-proven", "record"], "", ExitCode::Usage),
            (&["already-proven", "record", "--bad"], "", ExitCode::Usage),
            (
                &[
                    "already-proven",
                    "select",
                    "--root",
                    &d_s,
                    "--repository",
                    "o/r",
                    "--base-branch",
                    "main",
                    "--attempt",
                    "1",
                    "--max-age",
                    "60",
                    "--now",
                    "2026-04-15T10:00:00Z",
                    "--runs",
                    &jobs_s,
                    "--head",
                    &sha,
                    "--output",
                    &ans_s,
                ],
                "",
                ExitCode::Ok,
            ),
            (
                &[
                    "already-proven",
                    "select",
                    "--repository",
                    "o/r",
                    "--base-branch",
                    "main",
                    "--attempt",
                    "1",
                ],
                "{}",
                ExitCode::Ok,
            ),
            (&["already-proven", "select"], "", ExitCode::Usage),
            (&["already-proven", "select", "--bad"], "", ExitCode::Usage),
            (
                &[
                    "already-proven",
                    "judge",
                    "--root",
                    &d_s,
                    "--repository",
                    "o/r",
                    "--attempt",
                    "1",
                    "--run",
                    &jobs_s,
                    "--proven",
                    &prov_s,
                    "--timings",
                    &d_s,
                    "--head",
                    &sha,
                    "--max-age",
                    "60",
                    "--now",
                    "2026-04-15T10:00:00Z",
                    "--output",
                    &ans_s,
                ],
                "",
                ExitCode::Ok,
            ),
            (&["already-proven", "judge"], "", ExitCode::Usage),
            (&["already-proven", "judge", "--bad"], "", ExitCode::Usage),
            (
                &["changed", "--root", &d_s, "--", "echo", "{base}"],
                "",
                ExitCode::Ok,
            ),
            (&["changed"], "", ExitCode::Usage),
            (&["changed", "--root"], "", ExitCode::Usage),
            (&["changed", "--bad"], "", ExitCode::Usage),
            (
                &[
                    "with-service",
                    "--root",
                    &d_s,
                    "--boot",
                    "false",
                    "--ready",
                    "http://127.0.0.1:{port}/",
                    "--timeout",
                    "1",
                    "--env",
                    "A=1",
                ],
                "",
                ExitCode::Error,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "sh -c 'echo X >&2; exit 1'",
                    "--ready",
                    "http://127.0.0.1:{port}/",
                    "--refuses",
                    "X",
                ],
                "",
                ExitCode::Ok,
            ),
            (&["with-service"], "", ExitCode::Usage),
            (
                &[
                    "with-service",
                    "--boot",
                    "a",
                    "--ready",
                    "http://{host}:80/",
                ],
                "",
                ExitCode::Usage,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "a",
                    "--ready",
                    "ftp://127.0.0.1:80/",
                ],
                "",
                ExitCode::Usage,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "a",
                    "--ready",
                    "http://127.0.0.1:80/",
                    "--env",
                    "NOEQ",
                ],
                "",
                ExitCode::Usage,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "a",
                    "--ready",
                    "http://127.0.0.1:80/",
                    "--refuses",
                    "=bad",
                ],
                "",
                ExitCode::Usage,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "a",
                    "--ready",
                    "http://127.0.0.1:80/",
                    "--refuses",
                    "X",
                    "--",
                    "true",
                ],
                "",
                ExitCode::Usage,
            ),
            (&["with-service", "--root"], "", ExitCode::Usage),
            (&["with-service", "--timeout", "bad"], "", ExitCode::Usage),
            (&["with-service", "--graceful", "0"], "", ExitCode::Usage),
            (&["with-service", "--graceful", "bad"], "", ExitCode::Usage),
            (
                &["with-service", "--signal-after", "0"],
                "",
                ExitCode::Usage,
            ),
            (
                &["with-service", "--signal-after", "bad"],
                "",
                ExitCode::Usage,
            ),
            (&["with-service", "--listens", " "], "", ExitCode::Usage),
            (
                &["with-service", "--listens", "bad-ip"],
                "",
                ExitCode::Usage,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "a",
                    "--ready",
                    "http://127.0.0.1:80/",
                    "--refuses",
                    "X",
                    "--graceful",
                    "1",
                ],
                "",
                ExitCode::Usage,
            ),
            (
                &[
                    "with-service",
                    "--boot",
                    "false",
                    "--ready",
                    "http://127.0.0.1:{port}/",
                    "--timeout",
                    "0.2",
                    "--graceful",
                    "1",
                    "--signal-after",
                    "0.2",
                    "--listens",
                    "127.0.0.1",
                ],
                "",
                ExitCode::Error,
            ),
            (&["with-service", "--bad"], "", ExitCode::Usage),
            (&["gate-cache"], "", ExitCode::Usage),
            (&["gate-cache", "--key"], "", ExitCode::Usage),
            (&["gate-cache", "--key", "k"], "", ExitCode::Usage),
            (&["gate-cache", "--bad"], "", ExitCode::Usage),
        ];
        for &(argv, input, expected) in cases {
            assert_eq!(run_ci(argv, &dir, input).0, expected);
        }
        let abs_cache = dir.join("abs-cache").to_string_lossy().into_owned();
        let abs_rep = dir.join("abs-rep.jsonl").to_string_lossy().into_owned();
        let (gc_ok, gc_out, _) = run_ci(
            &[
                "gate-cache",
                "--key",
                "demo",
                "--root",
                &dir.to_string_lossy(),
                "--cache-dir",
                &abs_cache,
                "--report",
                &abs_rep,
                "--input",
                "missing",
                "--env",
                "PATH",
                "--version-cmd",
                "true",
                "--",
                "echo",
                "cached-hi",
            ],
            &dir,
            "",
        );
        assert_eq!(gc_ok, ExitCode::Ok);
        assert!(gc_out.contains("cached-hi"));
        let (gc_rel, _, _) = run_ci(
            &[
                "gate-cache",
                "--key",
                "demo2",
                "--cache-dir",
                "rel-cache",
                "--report",
                "rel.jsonl",
                "--",
                "true",
            ],
            &dir,
            "",
        );
        assert_eq!(gc_rel, ExitCode::Ok);
        let (gc_def, _, _) = run_ci(&["gate-cache", "--key", "demo3", "--", "true"], &dir, "");
        assert_eq!(gc_def, ExitCode::Ok);
        let req_out = dir.join("artifact.txt");
        write_ok(&req_out, "present\n");
        let (gc_ext, _, _) = run_ci(
            &[
                "gate-cache",
                "--key",
                "demo-ext",
                "--root",
                &dir.to_string_lossy(),
                "--tool",
                "@sh",
                "--required-output",
                "artifact.txt",
                "--write-ok",
                "done/ok.stamp",
                "--",
                "true",
            ],
            &dir,
            "",
        );
        assert_eq!(gc_ext, ExitCode::Ok);
        assert_eq!(
            fs::read_to_string(dir.join("done/ok.stamp")).unwrap_or_default(),
            "ok\n"
        );
        let sc_dir = dir.join("shadow-cache");
        let sc_s = sc_dir.to_string_lossy().into_owned();
        let (sc_warm, _, _) = run_ci(
            &[
                "gate-cache",
                "--key",
                "sc",
                "--root",
                &d_s,
                "--cache-dir",
                &sc_s,
                "--verdict-shadow",
                "--",
                "sh",
                "-c",
                "if [ -f fail.flag ]; then exit 1; else echo ok; fi",
            ],
            &dir,
            "",
        );
        assert_eq!(sc_warm, ExitCode::Ok);
        let _ = fs::write(dir.join("fail.flag"), "1\n");
        let (sc_bad, _, sc_err) = run_ci(
            &[
                "gate-cache",
                "--key",
                "sc",
                "--root",
                &d_s,
                "--cache-dir",
                &sc_s,
                "--verdict-shadow",
                "--",
                "sh",
                "-c",
                "if [ -f fail.flag ]; then exit 1; else echo ok; fi",
            ],
            &dir,
            "",
        );
        assert_eq!(sc_bad, ExitCode::Usage);
        assert!(sc_err.contains("CONTRADICTION:"));
        let _ = fs::remove_file(dir.join("fail.flag"));
        let (lb_code, _, _) = run_ci(
            &[
                "with-service",
                "--loopback-only",
                "--boot",
                "true",
                "--ready",
                "http://127.0.0.1:1/health",
                "--timeout",
                "0.05",
                "--",
                "true",
            ],
            &dir,
            "",
        );
        assert_eq!(lb_code, ExitCode::Error);
        assert_eq!(
            run_ci(
                &[
                    "changed", "--root", &d_s, "--base", "HEAD", "--", "echo", "{base}",
                ],
                &dir,
                ""
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(run_ci(&["changed", "--base"], &dir, "").0, ExitCode::Usage);
        assert_eq!(
            run_ci(
                &[
                    "report",
                    "demo-paths",
                    "--root",
                    &d_s,
                    "--produce",
                    "sh -c 'echo ok > rp.txt'",
                    "--path",
                    "rp.txt",
                    "--paths",
                    "src/**,crates/**",
                    "--reuse-tree",
                ],
                &dir,
                ""
            )
            .0,
            ExitCode::Ok
        );

        let (pl_c, pl_out, _) = run_ci(
            &[
                "plan",
                "--root",
                &d_s,
                "--base",
                "HEAD",
                "--head",
                "HEAD",
                "--target-seconds",
                "60",
                "--max-shards",
                "8",
                "--mutation-max-shards",
                "4",
                "--bite-max-shards",
                "4",
                "--json",
            ],
            &dir,
            "",
        );
        assert_eq!(pl_c, ExitCode::Ok);
        assert!(pl_out.contains("\"docs_only\""));
        assert_eq!(run_ci(&["plan", "--root", &d_s], &dir, "").0, ExitCode::Ok);
        for bad in [
            &["plan", "--root"][..],
            &["plan", "--base"],
            &["plan", "--head"],
            &["plan", "--target-seconds", "bad"],
            &["plan", "--max-shards", "bad"],
            &["plan", "--mutation-max-shards", "bad"],
            &["plan", "--bite-max-shards", "bad"],
            &["plan", "--bad"],
        ] {
            assert_eq!(run_ci(bad, &dir, "").0, ExitCode::Usage, "{bad:?}");
        }

        let runs_json = r#"[{"databaseId":1,"headSha":"oksha","status":"completed","conclusion":"success"},{"databaseId":2,"headSha":"badsha","status":"completed","conclusion":"failure"}]"#;
        let runs_file = dir.join("runs.json");
        write_ok(&runs_file, runs_json);
        let (sg_ok, sg_out, _) = run_ci(
            &["schedule-gate", "--sha", "oksha", "--json"],
            &dir,
            runs_json,
        );
        assert_eq!(sg_ok, ExitCode::Ok);
        assert!(sg_out.contains("\"action\":\"skip\""));
        let (gate_fail_code, _, _) = run_ci(
            &["schedule-gate", "--sha", "badsha", "--runs", "runs.json"],
            &dir,
            "",
        );
        assert_eq!(gate_fail_code, ExitCode::Error);
        assert_eq!(
            run_ci(
                &["schedule-gate", "--sha", "x", "--runs", "missing.json"],
                &dir,
                ""
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            run_ci(&["schedule-gate", "--sha", "x"], &dir, "not-json").0,
            ExitCode::Error
        );
        for bad in [
            &["schedule-gate"][..],
            &["schedule-gate", "--sha"],
            &["schedule-gate", "--runs"],
            &["schedule-gate", "--bad"],
        ] {
            assert_eq!(run_ci(bad, &dir, "").0, ExitCode::Usage, "{bad:?}");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
