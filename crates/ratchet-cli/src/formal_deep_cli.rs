use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::formal_deep::{
    RefineOptions, check_conservation, check_runtime_trace, load_state_machine_spec,
    parse_policy_spec, run_refinement, verify_policy,
};
use ratchet_core::runner::CommandExecutor;

fn write_output(stdout: &mut dyn Write, text: &str, json_mode: bool) -> ExitCode {
    let ok = if json_mode {
        writeln!(stdout, "{text}").is_ok()
    } else {
        write!(stdout, "{text}").is_ok()
    };
    if ok { ExitCode::Ok } else { ExitCode::Error }
}

fn next_arg<'a>(
    args: &[&'a str],
    idx: usize,
    cmd: &str,
    flag: &str,
    stderr: &mut dyn Write,
) -> Option<&'a str> {
    let val = args.get(idx + 1).copied();
    if val.is_none() {
        let _ = writeln!(stderr, "ratchet formal {cmd}: {flag} requires a value");
    }
    val
}

pub fn run_trace_check_cmd(
    args: &[&str],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut spec_path: Option<PathBuf> = None;
    let mut trace_path: Option<PathBuf> = None;
    let mut out_mermaid: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--spec" => {
                let Some(val) = next_arg(args, i, "trace-check", "--spec", stderr) else {
                    return ExitCode::Usage;
                };
                spec_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--trace" => {
                let Some(val) = next_arg(args, i, "trace-check", "--trace", stderr) else {
                    return ExitCode::Usage;
                };
                trace_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--out-mermaid" => {
                let Some(val) = next_arg(args, i, "trace-check", "--out-mermaid", stderr) else {
                    return ExitCode::Usage;
                };
                out_mermaid = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal trace-check: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let (Some(sp), Some(tp)) = (spec_path, trace_path) else {
        let _ = writeln!(
            stderr,
            "ratchet formal trace-check: --spec and --trace are required"
        );
        return ExitCode::Usage;
    };
    let spec = match load_state_machine_spec(&sp) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal trace-check: {err}");
            return ExitCode::Error;
        }
    };
    let trace_text = match fs::read_to_string(&tp) {
        Ok(t) => t,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal trace-check: {err}");
            return ExitCode::Error;
        }
    };
    let report = match check_runtime_trace(&spec, &trace_text) {
        Ok(r) => r,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal trace-check: {err}");
            return ExitCode::Error;
        }
    };
    if let Some(dest) = out_mermaid {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "ratchet formal trace-check: {err}");
            return ExitCode::Error;
        }
        if let Err(err) = fs::write(&dest, &report.mermaid) {
            let _ = writeln!(stderr, "ratchet formal trace-check: {err}");
            return ExitCode::Error;
        }
    }
    let body = if json_mode {
        report.to_json()
    } else {
        report.format_text()
    };
    let out_status = write_output(stdout, &body, json_mode);
    if out_status == ExitCode::Ok && report.passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

struct PolicyCliArgs {
    spec_path: PathBuf,
    compare_path: Option<PathBuf>,
    smt_out: Option<PathBuf>,
    solver_cmd: Option<String>,
    json_mode: bool,
}

fn parse_policy_cli_args(args: &[&str], stderr: &mut dyn Write) -> Option<PolicyCliArgs> {
    let mut spec_path: Option<PathBuf> = None;
    let mut compare_path: Option<PathBuf> = None;
    let mut smt_out: Option<PathBuf> = None;
    let mut solver_cmd: Option<String> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--spec" => {
                spec_path = Some(PathBuf::from(next_arg(
                    args, i, "policy", "--spec", stderr,
                )?));
                i += 2;
            }
            "--compare" => {
                compare_path = Some(PathBuf::from(next_arg(
                    args,
                    i,
                    "policy",
                    "--compare",
                    stderr,
                )?));
                i += 2;
            }
            "--smt-out" => {
                smt_out = Some(PathBuf::from(next_arg(
                    args,
                    i,
                    "policy",
                    "--smt-out",
                    stderr,
                )?));
                i += 2;
            }
            "--solver-cmd" => {
                solver_cmd = Some(next_arg(args, i, "policy", "--solver-cmd", stderr)?.to_owned());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal policy: unexpected argument '{other}'"
                );
                return None;
            }
        }
    }
    let Some(sp) = spec_path else {
        let _ = writeln!(stderr, "ratchet formal policy: --spec is required");
        return None;
    };
    Some(PolicyCliArgs {
        spec_path: sp,
        compare_path,
        smt_out,
        solver_cmd,
        json_mode,
    })
}

pub fn run_policy_cmd(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(cli) = parse_policy_cli_args(args, stderr) else {
        return ExitCode::Usage;
    };
    let spec_text = match fs::read_to_string(&cli.spec_path) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal policy: {err}");
            return ExitCode::Error;
        }
    };
    let spec = match parse_policy_spec(&spec_text) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal policy: {err}");
            return ExitCode::Error;
        }
    };
    let compare_spec = if let Some(cp) = cli.compare_path {
        let old_text = match fs::read_to_string(&cp) {
            Ok(s) => s,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet formal policy: {err}");
                return ExitCode::Error;
            }
        };
        match parse_policy_spec(&old_text) {
            Ok(s) => Some(s),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet formal policy: {err}");
                return ExitCode::Error;
            }
        }
    } else {
        None
    };
    let report = match verify_policy(
        &spec,
        compare_spec.as_ref(),
        cli.solver_cmd.as_deref(),
        cli.smt_out.as_deref(),
        cwd,
        executor,
    ) {
        Ok(r) => r,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal policy: {err}");
            return ExitCode::Error;
        }
    };
    let body = if cli.json_mode {
        report.to_json()
    } else {
        report.format_text()
    };
    let out_status = write_output(stdout, &body, cli.json_mode);
    if out_status == ExitCode::Ok && report.passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

struct RefineCliArgs {
    spec_path: PathBuf,
    opts: RefineOptions,
    out_test: Option<PathBuf>,
    json_mode: bool,
}

fn parse_refine_cli_args(args: &[&str], stderr: &mut dyn Write) -> Option<RefineCliArgs> {
    let mut spec_path: Option<PathBuf> = None;
    let mut impl_cmd: Option<String> = None;
    let mut inject_drift: Option<String> = None;
    let mut seeds = 16_u64;
    let mut exact_seed: Option<u64> = None;
    let mut steps = 20_usize;
    let mut out_test: Option<PathBuf> = None;
    let mut lang = String::from("python");
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--spec" => {
                spec_path = Some(PathBuf::from(next_arg(
                    args, i, "refine", "--spec", stderr,
                )?));
                i += 2;
            }
            "--impl-cmd" => {
                impl_cmd = Some(next_arg(args, i, "refine", "--impl-cmd", stderr)?.to_owned());
                i += 2;
            }
            "--inject-drift" => {
                inject_drift =
                    Some(next_arg(args, i, "refine", "--inject-drift", stderr)?.to_owned());
                i += 2;
            }
            "--seeds" => {
                let val = next_arg(args, i, "refine", "--seeds", stderr)?;
                let Ok(n) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet formal refine: invalid --seeds '{val}'");
                    return None;
                };
                seeds = n;
                i += 2;
            }
            "--seed" => {
                let val = next_arg(args, i, "refine", "--seed", stderr)?;
                let Ok(n) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet formal refine: invalid --seed '{val}'");
                    return None;
                };
                exact_seed = Some(n);
                i += 2;
            }
            "--steps" => {
                let val = next_arg(args, i, "refine", "--steps", stderr)?;
                let Ok(n) = val.parse::<usize>() else {
                    let _ = writeln!(stderr, "ratchet formal refine: invalid --steps '{val}'");
                    return None;
                };
                steps = n;
                i += 2;
            }
            "--out-test" => {
                out_test = Some(PathBuf::from(next_arg(
                    args,
                    i,
                    "refine",
                    "--out-test",
                    stderr,
                )?));
                i += 2;
            }
            "--lang" => {
                next_arg(args, i, "refine", "--lang", stderr)?.clone_into(&mut lang);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal refine: unexpected argument '{other}'"
                );
                return None;
            }
        }
    }
    let Some(sp) = spec_path else {
        let _ = writeln!(stderr, "ratchet formal refine: --spec is required");
        return None;
    };
    Some(RefineCliArgs {
        spec_path: sp,
        opts: RefineOptions {
            seeds,
            exact_seed,
            steps,
            impl_cmd,
            inject_drift,
            lang,
        },
        out_test,
        json_mode,
    })
}

pub fn run_refine_cmd(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(cli) = parse_refine_cli_args(args, stderr) else {
        return ExitCode::Usage;
    };
    let spec = match load_state_machine_spec(&cli.spec_path) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal refine: {err}");
            return ExitCode::Error;
        }
    };
    let model_name = cli
        .spec_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model")
        .to_owned();
    let report = match run_refinement(&spec, &model_name, &cli.opts, cwd, executor) {
        Ok(r) => r,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal refine: {err}");
            return ExitCode::Error;
        }
    };
    if !report.passed
        && let Some(dest) = cli.out_test
    {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "ratchet formal refine: {err}");
            return ExitCode::Error;
        }
        if let Err(err) = fs::write(&dest, &report.regression_test) {
            let _ = writeln!(stderr, "ratchet formal refine: {err}");
            return ExitCode::Error;
        }
    }
    let body = if cli.json_mode {
        report.to_json()
    } else {
        report.format_text()
    };
    let out_status = write_output(stdout, &body, cli.json_mode);
    if out_status == ExitCode::Ok && report.passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

pub fn run_conservation_cmd(
    args: &[&str],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut spec_path: Option<PathBuf> = None;
    let mut tx_path: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--spec" => {
                let Some(val) = next_arg(args, i, "conservation", "--spec", stderr) else {
                    return ExitCode::Usage;
                };
                spec_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--tx" => {
                let Some(val) = next_arg(args, i, "conservation", "--tx", stderr) else {
                    return ExitCode::Usage;
                };
                tx_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal conservation: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(sp) = spec_path else {
        let _ = writeln!(stderr, "ratchet formal conservation: --spec is required");
        return ExitCode::Usage;
    };
    let spec_text = match fs::read_to_string(&sp) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal conservation: {err}");
            return ExitCode::Error;
        }
    };
    let is_jsonl = sp
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    let extra_tx = if let Some(tp) = tx_path {
        match fs::read_to_string(&tp) {
            Ok(s) => Some(s),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet formal conservation: {err}");
                return ExitCode::Error;
            }
        }
    } else {
        None
    };
    let report = match check_conservation(&spec_text, is_jsonl, extra_tx.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal conservation: {err}");
            return ExitCode::Error;
        }
    };
    let body = if json_mode {
        report.to_json()
    } else {
        report.format_text()
    };
    let out_status = write_output(stdout, &body, json_mode);
    if out_status == ExitCode::Ok && report.passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}
