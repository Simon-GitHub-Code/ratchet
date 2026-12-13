use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::application_types::load_catalogue;
use ratchet_core::json::JsonValue;
use ratchet_core::pipeline::parity::{
    TELEMETRY_SIGNALS, TelemetrySinkOptions, run_criteria_digest, run_telemetry_sink,
    run_time_line, stamp_run_end, stamp_run_start,
};
use ratchet_core::pipeline::records::{
    DRIFT_DEFAULT_WINDOW, documents_cited, documents_expire, documents_passed,
    documents_prunable_line, documents_stale, measure_drift, resolve_plugin_dir, run_adr_renumber,
    run_plugin_pin, run_quotes_file,
};
use ratchet_core::pipeline::release::{
    release_bump, release_check, release_notes, run_publish_check,
};
use ratchet_core::pipeline::utils::{
    TIMED_DEFAULT_GRACE, evaluate_expect_outputs, lane_for, lane_touches, parse_host_port,
    question_proposals, record_question, run_fault_proxy, run_timed,
};
use ratchet_core::pipeline::workflow::{
    CompanionsOptions, DrainOptions, RouteOptions, run_companions, run_drain,
    run_feature_preflight, run_local_merge, run_route, run_split,
};

const fn map_exit(code: i32) -> ExitCode {
    match code {
        0 => ExitCode::Ok,
        2 => ExitCode::Usage,
        3 => ExitCode::Unjudged,
        _ => ExitCode::Error,
    }
}

fn map_timed_exit(code: i32) -> ExitCode {
    match code {
        0 => ExitCode::Ok,
        1 => ExitCode::Error,
        2 => ExitCode::Usage,
        3 => ExitCode::Unjudged,
        n => u8::try_from(n).map_or(ExitCode::Error, ExitCode::Custom),
    }
}

fn take_val<'a>(
    args: &[&'a str],
    i: &mut usize,
    cmd: &str,
    flag: &str,
    stderr: &mut dyn Write,
) -> Result<&'a str, ExitCode> {
    if let Some(val) = args.get(*i + 1) {
        *i += 2;
        Ok(*val)
    } else {
        let _ = writeln!(stderr, "ratchet {cmd}: {flag} requires a value");
        Err(ExitCode::Usage)
    }
}

pub fn run_lane_command(args: &[&str], cwd: &Path, stdout: &mut dyn Write) -> ExitCode {
    if let Some((&"--touches", rest)) = args.split_first() {
        let base = rest.first().copied().unwrap_or("");
        let wanted: Vec<String> = rest
            .get(1..)
            .unwrap_or(&[])
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let _ = writeln!(
            stdout,
            "{}",
            if lane_touches(cwd, base, &wanted) {
                "true"
            } else {
                "false"
            }
        );
        return ExitCode::Ok;
    }
    let base = args.first().copied().unwrap_or("");
    let _ = writeln!(stdout, "{}", lane_for(cwd, base));
    ExitCode::Ok
}

pub fn run_questions_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut action: Option<&str> = None;
    let mut root = cwd.to_path_buf();
    let mut skill = "";
    let mut key = "";
    let mut kind = "direction";
    let mut recommended = "no";
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "questions", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--skill" => match take_val(args, &mut i, "questions", "--skill", stderr) {
                Ok(v) => skill = v,
                Err(c) => return c,
            },
            "--key" => match take_val(args, &mut i, "questions", "--key", stderr) {
                Ok(v) => key = v,
                Err(c) => return c,
            },
            "--kind" => match take_val(args, &mut i, "questions", "--kind", stderr) {
                Ok(v) if matches!(v, "direction" | "irreversible" | "tooling") => kind = v,
                Ok(v) => {
                    let _ = writeln!(stderr, "ratchet questions: invalid --kind '{v}'");
                    return ExitCode::Usage;
                }
                Err(c) => return c,
            },
            "--recommended" => match take_val(args, &mut i, "questions", "--recommended", stderr) {
                Ok(v) if matches!(v, "yes" | "no") => recommended = v,
                Ok(v) => {
                    let _ = writeln!(stderr, "ratchet questions: invalid --recommended '{v}'");
                    return ExitCode::Usage;
                }
                Err(c) => return c,
            },
            act @ ("record" | "report") if action.is_none() => {
                action = Some(act);
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet questions: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match action {
        Some("record") => match record_question(&root, skill, key, kind, recommended) {
            Ok(msg) => {
                let _ = writeln!(stdout, "{msg}");
                ExitCode::Ok
            }
            Err((code, msg)) => {
                let _ = writeln!(stdout, "{msg}");
                map_exit(code)
            }
        },
        Some("report") => {
            for line in question_proposals(&root) {
                let _ = writeln!(stdout, "proposal: {line}");
            }
            ExitCode::Ok
        }
        _ => {
            let _ = writeln!(stderr, "ratchet questions: expected 'record' or 'report'");
            ExitCode::Usage
        }
    }
}

pub fn run_timed_command(args: &[&str], stderr: &mut dyn Write) -> ExitCode {
    let split = args.iter().position(|&a| a == "--");
    let (head, tail) = match split {
        Some(pos) => (&args[..pos], &args[pos + 1..]),
        None => (args, &[][..]),
    };
    let mut secs: Option<f64> = None;
    let mut grace = TIMED_DEFAULT_GRACE;
    let mut rest_cmd: Vec<String> = Vec::new();
    let mut i = 0;
    while i < head.len() {
        match head[i] {
            "--grace" => match take_val(head, &mut i, "timed", "--grace", stderr) {
                Ok(v) => match v.parse::<f64>() {
                    Ok(g) if g.is_finite() && g >= 0.0 => grace = g,
                    _ => {
                        let _ = writeln!(stderr, "ratchet timed: invalid --grace '{v}'");
                        return ExitCode::Usage;
                    }
                },
                Err(c) => return c,
            },
            other if secs.is_none() => match other.parse::<f64>() {
                Ok(s) if s.is_finite() && s > 0.0 => {
                    secs = Some(s);
                    i += 1;
                }
                _ => {
                    let _ = writeln!(
                        stderr,
                        "ratchet timed: seconds must be a positive finite number"
                    );
                    return ExitCode::Usage;
                }
            },
            other => {
                rest_cmd.push((*other).to_owned());
                i += 1;
            }
        }
    }
    let Some(seconds) = secs else {
        let _ = writeln!(stderr, "ratchet timed: missing <secs>");
        return ExitCode::Usage;
    };
    let command: Vec<String> = if split.is_some() {
        tail.iter().map(|s| (*s).to_owned()).collect()
    } else {
        rest_cmd
    };
    if command.is_empty() {
        let _ = writeln!(stderr, "ratchet timed: missing command after seconds");
        return ExitCode::Usage;
    }
    let (code, msg) = run_timed(&command, seconds, grace);
    if let Some(m) = msg {
        let _ = writeln!(stderr, "{m}");
    }
    map_timed_exit(code)
}

pub fn run_expect_outputs_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut base: Option<&str> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "expect-outputs", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--base" => match take_val(args, &mut i, "expect-outputs", "--base", stderr) {
                Ok(v) => base = Some(v),
                Err(c) => return c,
            },
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet expect-outputs: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let report = evaluate_expect_outputs(&root, base);
    if json_mode {
        let _ = writeln!(stdout, "{}", report.to_json());
    } else {
        let _ = write!(stdout, "{}", report.format_text());
    }
    ExitCode::Ok
}

pub fn run_fault_proxy_command(args: &[&str], cwd: &Path, stderr: &mut dyn Write) -> ExitCode {
    let split = args.iter().position(|&a| a == "--").unwrap_or(args.len());
    let flag_args = &args[..split];
    let command: Vec<String> = args
        .get(split + 1..)
        .unwrap_or(&[])
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let mut upstream: Option<String> = None;
    let mut listen = String::from("127.0.0.1:0");
    let mut control = String::from("127.0.0.1:0");
    let mut i = 0;
    while i < flag_args.len() {
        match flag_args[i] {
            "--upstream" => {
                match take_val(flag_args, &mut i, "fault-proxy", "--upstream", stderr) {
                    Ok(v) => upstream = Some(v.to_owned()),
                    Err(c) => return c,
                }
            }
            "--listen" => match take_val(flag_args, &mut i, "fault-proxy", "--listen", stderr) {
                Ok(v) => v.clone_into(&mut listen),
                Err(c) => return c,
            },
            "--control" => match take_val(flag_args, &mut i, "fault-proxy", "--control", stderr) {
                Ok(v) => v.clone_into(&mut control),
                Err(c) => return c,
            },
            other => {
                let _ = writeln!(stderr, "ratchet fault-proxy: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let Some(up) = upstream else {
        let _ = writeln!(stderr, "ratchet fault-proxy: --upstream is required");
        return ExitCode::Usage;
    };
    if command.is_empty() {
        let _ = writeln!(stderr, "ratchet fault-proxy: needs a command after --");
        return ExitCode::Usage;
    }
    for spec in [&up, &listen, &control] {
        if let Err(err) = parse_host_port(spec) {
            let _ = writeln!(stderr, "ratchet fault-proxy: {err}");
            return ExitCode::Usage;
        }
    }
    match run_fault_proxy(&up, &listen, &control, &command, cwd) {
        Ok(code) => map_exit(code),
        Err(err) => {
            let _ = writeln!(stderr, "tcp_fault_proxy: {err}");
            ExitCode::Error
        }
    }
}

pub fn run_quotes_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut findings: Option<PathBuf> = None;
    let mut root = cwd.to_path_buf();
    let mut records = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "quotes", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--record" => match take_val(args, &mut i, "quotes", "--record", stderr) {
                Ok(v) => records.push(v.to_owned()),
                Err(c) => return c,
            },
            other if !other.starts_with('-') && findings.is_none() => {
                findings = Some(PathBuf::from(other));
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet quotes: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let Some(fpath) = findings else {
        let _ = writeln!(stderr, "ratchet quotes: missing <findings.json>");
        return ExitCode::Usage;
    };
    match run_quotes_file(&fpath, &root, &records) {
        Ok(verdict) => {
            let _ = writeln!(stdout, "{}", verdict.to_json_pretty());
            if verdict.not_found.is_empty() {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        Err(err) => {
            let _ = writeln!(
                stderr,
                "quote check: {} cannot be read: {err}",
                fpath.display()
            );
            ExitCode::Usage
        }
    }
}

pub fn run_adr_renumber_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut base: Option<&str> = None;
    let mut file_arg: Option<&str> = None;
    let mut nums: Vec<u32> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "adr-renumber", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--base" => match take_val(args, &mut i, "adr-renumber", "--base", stderr) {
                Ok(v) => base = Some(v),
                Err(c) => return c,
            },
            "--file" => match take_val(args, &mut i, "adr-renumber", "--file", stderr) {
                Ok(v) => file_arg = Some(v),
                Err(c) => return c,
            },
            other if !other.starts_with('-') && nums.len() < 2 => {
                match other.parse::<u32>() {
                    Ok(n) if n > 0 => nums.push(n),
                    _ => {
                        let _ = writeln!(
                            stderr,
                            "ratchet adr-renumber: '{other}' is not a positive integer"
                        );
                        return ExitCode::Usage;
                    }
                }
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet adr-renumber: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    if nums.len() != 2 {
        let _ = writeln!(stderr, "ratchet adr-renumber: requires <source> <target>");
        return ExitCode::Usage;
    }
    match run_adr_renumber(&root, nums[0], nums[1], file_arg, base) {
        Ok(res) => {
            let _ = writeln!(stdout, "renamed {} -> {}", res.old_rel, res.new_rel);
            if res.updated.is_empty() {
                let _ = writeln!(stdout, "no citations updated");
            } else {
                for (rel, count) in res.updated {
                    let noun = if count == 1 { "line" } else { "lines" };
                    let _ = writeln!(stdout, "updated {rel} ({count} {noun})");
                }
            }
            ExitCode::Ok
        }
        Err(err) => {
            let _ = writeln!(stderr, "adr_renumber: {err}");
            ExitCode::Error
        }
    }
}

pub fn run_drift_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut window = DRIFT_DEFAULT_WINDOW;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "drift", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--window" => match take_val(args, &mut i, "drift", "--window", stderr) {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if n > 0 => window = n,
                    _ => {
                        let _ = writeln!(stderr, "ratchet drift: invalid --window '{v}'");
                        return ExitCode::Usage;
                    }
                },
                Err(c) => return c,
            },
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet drift: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let report = measure_drift(&root, window);
    if json_mode {
        let _ = writeln!(stdout, "{}", report.to_json_pretty());
    } else if let Some(prop) = report.proposal {
        let _ = writeln!(stdout, "{prop}");
    } else {
        let _ = writeln!(
            stdout,
            "drift: clean ({} product changes inspected)",
            report.commits
        );
    }
    ExitCode::Ok
}

pub fn run_documents_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut action: Option<&str> = None;
    let mut pages = Vec::new();
    let mut root = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "documents", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            act @ ("expire" | "cited" | "stale" | "passed" | "prunable") if action.is_none() => {
                action = Some(act);
                i += 1;
            }
            other if !other.starts_with('-') && action.is_some() => {
                pages.push((*other).to_owned());
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet documents: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match action {
        Some("cited") => {
            if pages.is_empty() {
                let _ = writeln!(
                    stderr,
                    "ratchet documents: cited needs the files whose citations it reads"
                );
                return ExitCode::Usage;
            }
            let findings = documents_cited(&root, &pages);
            for f in &findings {
                let _ = writeln!(stdout, "{f}");
            }
            if findings.is_empty() {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        Some("stale") => {
            for (page, path) in documents_stale(&root) {
                let _ = writeln!(stdout, "{page}\t{path}");
            }
            ExitCode::Ok
        }
        Some("prunable") => {
            let _ = writeln!(stdout, "{}", documents_prunable_line(&root));
            ExitCode::Ok
        }
        Some("passed") => match documents_passed(&root) {
            Ok(msg) => {
                let _ = writeln!(stdout, "{msg}");
                ExitCode::Ok
            }
            Err(msg) => {
                let _ = writeln!(stdout, "{msg}");
                ExitCode::Error
            }
        },
        Some("expire") => {
            let (ok, lines) = documents_expire(&root);
            for l in lines {
                let _ = writeln!(stdout, "{l}");
            }
            if ok { ExitCode::Ok } else { ExitCode::Error }
        }
        _ => {
            let _ = writeln!(
                stderr,
                "ratchet documents: expected expire|cited|stale|passed|prunable"
            );
            ExitCode::Usage
        }
    }
}

pub fn run_plugin_pin_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut plugin: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "plugin-pin", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--plugin" => match take_val(args, &mut i, "plugin-pin", "--plugin", stderr) {
                Ok(v) => plugin = Some(PathBuf::from(v)),
                Err(c) => return c,
            },
            other => {
                let _ = writeln!(stderr, "ratchet plugin-pin: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let resolved = plugin
        .or_else(|| resolve_plugin_dir(&root))
        .unwrap_or_default();
    let (ok, lines) = run_plugin_pin(&root, &resolved);
    for l in lines {
        let _ = writeln!(stdout, "{l}");
    }
    if ok { ExitCode::Ok } else { ExitCode::Error }
}

#[allow(clippy::too_many_lines)]
pub fn run_release_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some((&sub, rest)) = args.split_first() else {
        let _ = writeln!(
            stderr,
            "ratchet release: missing subcommand (bump|check|publish-check)"
        );
        return ExitCode::Usage;
    };
    match sub {
        "bump" => {
            let mut repo = cwd.to_path_buf();
            let mut existing = false;
            let mut notes: Option<&str> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--repo" => match take_val(rest, &mut i, "release bump", "--repo", stderr) {
                        Ok(v) => repo = PathBuf::from(v),
                        Err(c) => return c,
                    },
                    "--notes" => match take_val(rest, &mut i, "release bump", "--notes", stderr) {
                        Ok(v) => notes = Some(v),
                        Err(c) => return c,
                    },
                    "--existing" => {
                        existing = true;
                        i += 1;
                    }
                    other => {
                        let _ = writeln!(
                            stderr,
                            "ratchet release bump: unexpected argument '{other}'"
                        );
                        return ExitCode::Usage;
                    }
                }
            }
            let res = match notes {
                Some(ver) => release_notes(&repo, ver),
                None => release_bump(&repo, existing),
            };
            match res {
                Ok(out) => {
                    let _ = writeln!(stdout, "{out}");
                    ExitCode::Ok
                }
                Err(err) => {
                    let _ = writeln!(stderr, "release: {err}");
                    ExitCode::Error
                }
            }
        }
        "check" => {
            let mut tag: Option<&str> = None;
            let mut remote = "origin";
            let mut local = false;
            let mut main_ref = "origin/main";
            let mut repo = cwd.to_path_buf();
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--remote" => match take_val(rest, &mut i, "release check", "--remote", stderr)
                    {
                        Ok(v) => remote = v,
                        Err(c) => return c,
                    },
                    "--main" => match take_val(rest, &mut i, "release check", "--main", stderr) {
                        Ok(v) => main_ref = v,
                        Err(c) => return c,
                    },
                    "--repo" => match take_val(rest, &mut i, "release check", "--repo", stderr) {
                        Ok(v) => repo = PathBuf::from(v),
                        Err(c) => return c,
                    },
                    "--local" => {
                        local = true;
                        i += 1;
                    }
                    other if !other.starts_with('-') && tag.is_none() => {
                        tag = Some(other);
                        i += 1;
                    }
                    other => {
                        let _ = writeln!(
                            stderr,
                            "ratchet release check: unexpected argument '{other}'"
                        );
                        return ExitCode::Usage;
                    }
                }
            }
            let Some(t) = tag else {
                let _ = writeln!(stderr, "ratchet release check: missing <tag>");
                return ExitCode::Usage;
            };
            let (ok, lines) = release_check(&repo, t, local, remote, main_ref);
            for l in lines {
                let _ = writeln!(stdout, "{l}");
            }
            if ok { ExitCode::Ok } else { ExitCode::Error }
        }
        "publish-check" => run_publish_check_command(rest, cwd, stdout, stderr),
        other => {
            let _ = writeln!(stderr, "ratchet release: unknown subcommand '{other}'");
            ExitCode::Usage
        }
    }
}

pub fn run_publish_check_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut start: Option<PathBuf> = None;
    let mut root = cwd.to_path_buf();
    let mut before_resume = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "publish-check", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--before-resume" => {
                before_resume = true;
                i += 1;
            }
            other if !other.starts_with('-') && start.is_none() => {
                start = Some(PathBuf::from(other));
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet publish-check: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(sp) = start else {
        let _ = writeln!(stderr, "ratchet publish-check: missing <start.json>");
        return ExitCode::Usage;
    };
    let (code, lines) = run_publish_check(&sp, &root, before_resume);
    for l in lines {
        let _ = writeln!(stdout, "{l}");
    }
    map_exit(code)
}

#[allow(clippy::too_many_lines)]
pub fn run_telemetry_sink_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let split = args.iter().position(|&a| a == "--").unwrap_or(args.len());
    let flag_args = &args[..split];
    let command: Vec<String> = args
        .get(split + 1..)
        .unwrap_or(&[])
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let mut service: Option<String> = None;
    let mut require_raw = String::from("traces,metrics,logs");
    let mut wait_secs = 10.0_f64;
    let mut port = 0_u16;
    let mut telemetry_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < flag_args.len() {
        match flag_args[i] {
            "--service" => match take_val(flag_args, &mut i, "telemetry-sink", "--service", stderr)
            {
                Ok(v) => service = Some(v.to_owned()),
                Err(c) => return c,
            },
            "--require" => match take_val(flag_args, &mut i, "telemetry-sink", "--require", stderr)
            {
                Ok(v) => v.clone_into(&mut require_raw),
                Err(c) => return c,
            },
            "--wait" => match take_val(flag_args, &mut i, "telemetry-sink", "--wait", stderr) {
                Ok(v) => match v.parse::<f64>() {
                    Ok(w) if w.is_finite() && w >= 0.0 => wait_secs = w,
                    _ => {
                        let _ = writeln!(stderr, "ratchet telemetry-sink: invalid --wait '{v}'");
                        return ExitCode::Usage;
                    }
                },
                Err(c) => return c,
            },
            "--port" => match take_val(flag_args, &mut i, "telemetry-sink", "--port", stderr) {
                Ok(v) => {
                    if let Ok(p) = v.parse::<u16>() {
                        port = p;
                    } else {
                        let _ = writeln!(stderr, "ratchet telemetry-sink: invalid --port '{v}'");
                        return ExitCode::Usage;
                    }
                }
                Err(c) => return c,
            },
            "--telemetry-dir" => {
                match take_val(
                    flag_args,
                    &mut i,
                    "telemetry-sink",
                    "--telemetry-dir",
                    stderr,
                ) {
                    Ok(v) => telemetry_dir = Some(PathBuf::from(v)),
                    Err(c) => return c,
                }
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet telemetry-sink: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(service) = service else {
        let _ = writeln!(stderr, "ratchet telemetry-sink: --service is required");
        return ExitCode::Usage;
    };
    let required: Vec<String> = require_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if required.is_empty()
        || required
            .iter()
            .any(|s| !TELEMETRY_SIGNALS.contains(&s.as_str()))
        || command.is_empty()
    {
        let _ = writeln!(
            stderr,
            "ratchet telemetry-sink: needs signals from traces,metrics,logs and a command after --"
        );
        return ExitCode::Usage;
    }
    let outcome = run_telemetry_sink(&TelemetrySinkOptions {
        service,
        require: required,
        wait_secs,
        port,
        telemetry_dir,
        command,
        cwd: cwd.to_path_buf(),
    });
    for line in &outcome.lines {
        let _ = writeln!(stdout, "{line}");
    }
    map_exit(outcome.exit_code)
}

pub fn run_application_types_command(
    args: &[&str],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if let Some(bad) = args.iter().find(|a| a.starts_with('-')) {
        let _ = writeln!(
            stderr,
            "ratchet application-types: unexpected argument '{bad}'"
        );
        return ExitCode::Usage;
    }
    let cat = load_catalogue();
    match cat.evaluate_types(args) {
        Ok(lines) => {
            for line in lines {
                let _ = writeln!(stdout, "{line}");
            }
            ExitCode::Ok
        }
        Err(msg) => {
            let _ = writeln!(stdout, "{msg}");
            ExitCode::Usage
        }
    }
}

pub fn run_run_time_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut action: Option<&str> = None;
    let mut root = cwd.to_path_buf();
    let mut branch: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "run-time", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--branch" => match take_val(args, &mut i, "run-time", "--branch", stderr) {
                Ok(v) => branch = Some(v),
                Err(c) => return c,
            },
            act @ ("start" | "end" | "line") if action.is_none() => {
                action = Some(act);
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet run-time: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match action {
        Some("start") => {
            stamp_run_start(&root, branch);
            ExitCode::Ok
        }
        Some("end") => {
            stamp_run_end(&root);
            ExitCode::Ok
        }
        Some("line") => {
            let _ = writeln!(stdout, "{}", run_time_line(&root));
            ExitCode::Ok
        }
        _ => {
            let _ = writeln!(stderr, "ratchet run-time: expected start|end|line");
            ExitCode::Usage
        }
    }
}

pub fn run_criteria_digest_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut pos: Vec<&str> = Vec::new();
    for &arg in args {
        if arg.starts_with('-') {
            let _ = writeln!(
                stderr,
                "ratchet criteria-digest: unexpected argument '{arg}'"
            );
            return ExitCode::Usage;
        }
        pos.push(arg);
    }
    if pos.is_empty() || pos.len() > 2 {
        let _ = writeln!(
            stderr,
            "ratchet criteria-digest: requires <heading> [<file>]"
        );
        return ExitCode::Usage;
    }
    let heading = pos[0];
    let (source, body) = if let Some(&file_arg) = pos.get(1) {
        let path = PathBuf::from(file_arg);
        let resolved = if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        };
        match fs::read(&resolved) {
            Ok(bytes) => (file_arg.to_owned(), bytes),
            Err(err) => {
                let _ = writeln!(stderr, "criteria digest: {file_arg} cannot be read: {err}");
                return ExitCode::Usage;
            }
        }
    } else {
        let mut buf = Vec::new();
        if let Err(err) = stdin.read_to_end(&mut buf) {
            let _ = writeln!(stderr, "criteria digest: stdin cannot be read: {err}");
            return ExitCode::Usage;
        }
        (String::from("stdin"), buf)
    };
    let (code, digest, err_msg) = run_criteria_digest(heading, &body, &source, cwd);
    if let Some(msg) = err_msg {
        let _ = writeln!(stderr, "{msg}");
    } else {
        let _ = stdout.write_all(&digest);
    }
    map_exit(code)
}

pub fn run_companions_command(
    args: &[&str],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut opts = CompanionsOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--check" => {
                opts.check = true;
                i += 1;
            }
            "--require-installed" => {
                opts.require_installed = true;
                i += 1;
            }
            "--json" => {
                opts.as_json = true;
                i += 1;
            }
            "--preamble" => {
                opts.preamble = true;
                i += 1;
            }
            "--roles" => {
                opts.roles = true;
                i += 1;
            }
            "--config" => {
                opts.config = true;
                i += 1;
            }
            "--discover" => {
                opts.discover = true;
                i += 1;
            }
            "--home" => match take_val(args, &mut i, "companions", "--home", stderr) {
                Ok(v) => opts.home = Some(PathBuf::from(v)),
                Err(c) => return c,
            },
            "--root" => match take_val(args, &mut i, "companions", "--root", stderr) {
                Ok(v) => opts.root = Some(PathBuf::from(v)),
                Err(c) => return c,
            },
            "--plugin-dir" => match take_val(args, &mut i, "companions", "--plugin-dir", stderr) {
                Ok(v) => {
                    let Some((name, path)) = v.split_once('=') else {
                        let _ = writeln!(stderr, "companions: expected NAME=PATH, got '{v}'");
                        return ExitCode::Usage;
                    };
                    if name.trim().is_empty() || path.trim().is_empty() {
                        let _ = writeln!(stderr, "companions: expected NAME=PATH, got '{v}'");
                        return ExitCode::Usage;
                    }
                    opts.plugin_dirs
                        .insert(name.trim().to_owned(), PathBuf::from(path.trim()));
                }
                Err(c) => return c,
            },
            other => {
                let _ = writeln!(stderr, "ratchet companions: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let (code, text) = run_companions(&opts);
    let _ = write!(stdout, "{text}");
    map_exit(code)
}

pub fn run_feature_preflight_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut ticket_ref: Option<&str> = None;
    let mut root = cwd.to_path_buf();
    let mut base: Option<&str> = None;
    let mut branch: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "feature-preflight", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--base" => match take_val(args, &mut i, "feature-preflight", "--base", stderr) {
                Ok(v) => base = Some(v),
                Err(c) => return c,
            },
            "--branch" => match take_val(args, &mut i, "feature-preflight", "--branch", stderr) {
                Ok(v) => branch = Some(v),
                Err(c) => return c,
            },
            other if !other.starts_with('-') && ticket_ref.is_none() => {
                ticket_ref = Some(other);
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet feature-preflight: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(tref) = ticket_ref else {
        let _ = writeln!(stderr, "ratchet feature-preflight: missing <ref>");
        return ExitCode::Usage;
    };
    let report = run_feature_preflight(&root, tref, base, branch);
    let _ = writeln!(stdout, "{}", report.to_json_pretty());
    for f in &report.failures {
        let _ = writeln!(stderr, "preflight: {}: {}", f.check, f.detail);
        let _ = writeln!(stderr, "  produce: {}", f.produce);
    }
    let _ = writeln!(
        stderr,
        "preflight: {}",
        if report.ok { "green" } else { "red" }
    );
    if report.ok {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

pub fn run_split_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut action: Option<&str> = None;
    let mut ticket_ref: Option<&str> = None;
    let mut plan_path: Option<PathBuf> = None;
    let mut root = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "split", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--plan" => match take_val(args, &mut i, "split", "--plan", stderr) {
                Ok(v) => plan_path = Some(PathBuf::from(v)),
                Err(c) => return c,
            },
            "--offline" => i += 1,
            act @ ("check" | "apply") if action.is_none() => {
                action = Some(act);
                i += 1;
            }
            other if !other.starts_with('-') && ticket_ref.is_none() => {
                ticket_ref = Some(other);
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet split: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let (Some(act), Some(tref), Some(plan)) = (action, ticket_ref, plan_path) else {
        let _ = writeln!(
            stderr,
            "ratchet split: requires <check|apply> <ref> --plan <file>"
        );
        return ExitCode::Usage;
    };
    match run_split(&root, act, tref, &plan) {
        Ok((children, refused)) => {
            if !refused.is_empty() {
                for r in refused {
                    let _ = writeln!(stdout, "split: refused: {r}");
                }
                return ExitCode::Error;
            }
            let obj = JsonValue::Object(vec![(
                String::from("children"),
                JsonValue::Array(children.into_iter().map(JsonValue::Str).collect()),
            )]);
            let _ = writeln!(stdout, "{}", obj.to_json());
            ExitCode::Ok
        }
        Err(err) => {
            let _ = writeln!(stdout, "split: the plan does not read: {err}");
            ExitCode::Usage
        }
    }
}

pub fn run_route_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut opts = RouteOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "route", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--decline" => match take_val(args, &mut i, "route", "--decline", stderr) {
                Ok(v) => opts.decline = Some(v.to_owned()),
                Err(c) => return c,
            },
            "--repo" => match take_val(args, &mut i, "route", "--repo", stderr) {
                Ok(v) => opts.repos.push(PathBuf::from(v)),
                Err(c) => return c,
            },
            "--offline" => {
                opts.offline = true;
                i += 1;
            }
            "--fast" => {
                opts.fast = true;
                i += 1;
            }
            "--json" => {
                opts.as_json = true;
                i += 1;
            }
            "--summary" => {
                opts.summary = true;
                i += 1;
            }
            "--fleet" => {
                opts.fleet = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet route: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let (code, text) = run_route(&root, &opts);
    let _ = write!(stdout, "{text}");
    map_exit(code)
}

pub fn run_merge_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut branch: Option<&str> = None;
    let mut records = false;
    let mut deep = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "merge", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--records" => {
                records = true;
                i += 1;
            }
            "--deep" => {
                deep = true;
                i += 1;
            }
            other if !other.starts_with('-') && branch.is_none() => {
                branch = Some(other);
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet merge: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if deep && (records || branch.is_some()) {
        let _ = writeln!(
            stderr,
            "ratchet merge: --deep takes no branch and no --records"
        );
        return ExitCode::Usage;
    }
    if !deep && records == branch.is_some() {
        let _ = writeln!(stderr, "ratchet merge: name a branch, or pass --records");
        return ExitCode::Usage;
    }
    let (code, lines) = run_local_merge(&root, branch, records, deep);
    for l in lines {
        let _ = writeln!(stdout, "{l}");
    }
    map_exit(code)
}

pub fn run_drain_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut opts = DrainOptions {
        concurrency: 2,
        outcome: String::from("waits"),
        ..DrainOptions::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => match take_val(args, &mut i, "drain", "--root", stderr) {
                Ok(v) => root = PathBuf::from(v),
                Err(c) => return c,
            },
            "--concurrency" => match take_val(args, &mut i, "drain", "--concurrency", stderr) {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if n > 0 => opts.concurrency = n,
                    _ => {
                        let _ = writeln!(stderr, "ratchet drain: invalid --concurrency '{v}'");
                        return ExitCode::Usage;
                    }
                },
                Err(c) => return c,
            },
            "--outcome" => match take_val(args, &mut i, "drain", "--outcome", stderr) {
                Ok(v) if matches!(v, "merged" | "waits" | "parked") => {
                    v.clone_into(&mut opts.outcome);
                }
                Ok(v) => {
                    let _ = writeln!(stderr, "ratchet drain: invalid --outcome '{v}'");
                    return ExitCode::Usage;
                }
                Err(c) => return c,
            },
            "--reason" => match take_val(args, &mut i, "drain", "--reason", stderr) {
                Ok(v) => opts.reasons.push(v.to_owned()),
                Err(c) => return c,
            },
            "--result" => match take_val(args, &mut i, "drain", "--result", stderr) {
                Ok(v) => opts.result_path = Some(PathBuf::from(v)),
                Err(c) => return c,
            },
            "--plan" => match take_val(args, &mut i, "drain", "--plan", stderr) {
                Ok(v) => opts.plan_path = Some(PathBuf::from(v)),
                Err(c) => return c,
            },
            "--drain" => match take_val(args, &mut i, "drain", "--drain", stderr) {
                Ok(v) => v.clone_into(&mut opts.drain_token),
                Err(c) => return c,
            },
            "--offline" => {
                opts.offline = true;
                i += 1;
            }
            "--all" => {
                opts.everything = true;
                i += 1;
            }
            "--final" => {
                opts.final_check = true;
                i += 1;
            }
            "--take-over" => {
                opts.take_over = true;
                i += 1;
            }
            other if !other.starts_with('-') && opts.action.is_empty() => {
                other.clone_into(&mut opts.action);
                i += 1;
            }
            other if !other.starts_with('-') && opts.ticket_ref.is_none() => {
                opts.ticket_ref = Some((*other).to_owned());
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet drain: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if opts.action.is_empty() {
        let _ = writeln!(
            stderr,
            "ratchet drain: missing action (plan|open|update|check|land|close|quarantine|split|clean|report|restore)"
        );
        return ExitCode::Usage;
    }
    let (code, text) = run_drain(&root, &opts);
    let _ = write!(stdout, "{text}");
    map_exit(code)
}

#[cfg(test)]
#[allow(clippy::too_many_lines)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use ratchet_core::ExitCode;

    use super::*;

    static PCMD_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = PCMD_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-pcmd-{label}-{}-{seq}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        let stdout = out
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        assert!(stdout.is_some());
        if args.first() == Some(&"init") {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "user.name", "T"])
                .output();
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "user.email", "t@t"])
                .output();
        }
        stdout.unwrap_or_default()
    }

    fn call(f: impl FnOnce(&mut Vec<u8>, &mut Vec<u8>) -> ExitCode) -> (ExitCode, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = f(&mut out, &mut err);
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    #[test]
    fn cli_lane_questions_timed_expect_and_fault_proxy() {
        let dir = temp_dir("util");
        let ds = dir.to_string_lossy().into_owned();

        let (c, o, _) = call(|out, _| run_lane_command(&[], &dir, out));
        assert_eq!(c, ExitCode::Ok);
        assert_eq!(o.trim(), "full");
        let (c2, o2, _) = call(|out, _| run_lane_command(&["--touches", "", "a.py"], &dir, out));
        assert_eq!(c2, ExitCode::Ok);
        assert_eq!(o2.trim(), "true");

        for bad in [
            &["--root"][..],
            &["--skill"],
            &["--key"],
            &["--kind"],
            &["--kind", "bad"],
            &["--recommended"],
            &["--recommended", "maybe"],
            &["--bogus"],
            &[],
        ] {
            assert_eq!(
                call(|o, e| run_questions_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_questions_command(
                &[
                    "record",
                    "--root",
                    &ds,
                    "--skill",
                    "Bad",
                    "--key",
                    "k",
                    "--kind",
                    "tooling",
                    "--recommended",
                    "yes"
                ],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Usage
        );
        for _ in 0..3 {
            assert_eq!(
                call(|o, e| run_questions_command(
                    &[
                        "record",
                        "--root",
                        &ds,
                        "--skill",
                        "adopt",
                        "--key",
                        "k-one",
                        "--kind",
                        "tooling",
                        "--recommended",
                        "yes"
                    ],
                    &dir,
                    o,
                    e
                ))
                .0,
                ExitCode::Ok
            );
        }
        let (rq_c, rq_o, _) =
            call(|o, e| run_questions_command(&["report", "--root", &ds], &dir, o, e));
        assert_eq!(rq_c, ExitCode::Ok);
        assert!(rq_o.contains("proposal:"));

        for bad in [
            &[][..],
            &["--grace"],
            &["--grace", "-1"],
            &["0"],
            &["1"],
            &["1", "--"],
        ] {
            assert_eq!(call(|_, e| run_timed_command(bad, e)).0, ExitCode::Usage);
        }
        assert_eq!(
            call(|_, e| run_timed_command(&["2", "--grace", "0.1", "--", "true"], e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|_, e| run_timed_command(&["2", "true"], e)).0,
            ExitCode::Ok
        );
        assert_eq!(map_timed_exit(0), ExitCode::Ok);
        assert_eq!(map_timed_exit(1), ExitCode::Error);
        assert_eq!(map_timed_exit(2), ExitCode::Usage);
        assert_eq!(map_timed_exit(3), ExitCode::Unjudged);
        assert_eq!(map_timed_exit(42), ExitCode::Custom(42));
        assert_eq!(map_timed_exit(-1), ExitCode::Error);
        assert_eq!(
            call(|_, e| run_timed_command(&["0.05", "--grace", "0.05", "--", "sleep", "5"], e)).0,
            ExitCode::Custom(124)
        );

        for bad in [&["--root"][..], &["--base"], &["--bad"]] {
            assert_eq!(
                call(|o, e| run_expect_outputs_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_expect_outputs_command(&["--root", &ds, "--base", "main"], &dir, o, e))
                .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_expect_outputs_command(&["--root", &ds, "--json"], &dir, o, e)).0,
            ExitCode::Ok
        );

        for bad in [
            &[][..],
            &["--upstream"],
            &["--listen"],
            &["--control"],
            &["--bad"],
            &["--upstream", "127.0.0.1:80"],
            &["--upstream", "bad", "--", "true"],
        ] {
            assert_eq!(
                call(|_, e| run_fault_proxy_command(bad, &dir, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|_, e| run_fault_proxy_command(
                &[
                    "--upstream",
                    "127.0.0.1:1",
                    "--listen",
                    "127.0.0.1:0",
                    "--control",
                    "127.0.0.1:0",
                    "--",
                    "true"
                ],
                &dir,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|_, e| run_fault_proxy_command(
                &["--upstream", "127.0.0.1:1", "--", "__no_such_bin__"],
                &dir,
                e
            ))
            .0,
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_quotes_adr_drift_documents_plugin_pin_and_release() {
        let dir = temp_dir("rec");
        let ds = dir.to_string_lossy().into_owned();
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join("docs/adr")).is_ok());
        assert!(fs::create_dir_all(dir.join(".claude-plugin")).is_ok());
        assert!(fs::write(dir.join("AGENTS.md"), "Rule one.\n").is_ok());
        assert!(fs::write(dir.join("docs/adr/0001-x.md"), "# ADR 0001\n").is_ok());
        assert!(
            fs::write(
                dir.join(".claude-plugin/plugin.json"),
                "{\"version\":\"0.1.0\"}\n"
            )
            .is_ok()
        );
        assert!(fs::write(dir.join("CHANGELOG.md"), "## 0.1.0\n\n- Init\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        let fpath = dir.join("f.json");
        let fp = fpath.to_string_lossy().into_owned();
        assert!(fs::write(&fpath, r#"[{"severity":"major","title":"t","breaks":{"record":"AGENTS.md","quote":"Rule one."}}]"#).is_ok());
        for bad in [&[][..], &["--root"], &["--record"], &["--bad"]] {
            assert_eq!(
                call(|o, e| run_quotes_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_quotes_command(
                &[&fp, "--root", &ds, "--record", "x=AGENTS.md"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert!(fs::write(&fpath, r#"[{"severity":"blocker","title":"m"}]"#).is_ok());
        assert_eq!(
            call(|o, e| run_quotes_command(&[&fp, "--root", &ds], &dir, o, e)).0,
            ExitCode::Error
        );
        assert_eq!(
            call(|o, e| run_quotes_command(&["missing.json"], &dir, o, e)).0,
            ExitCode::Usage
        );

        for bad in [
            &[][..],
            &["--root"],
            &["--base"],
            &["--file"],
            &["0", "2"],
            &["--bad"],
            &["1"],
        ] {
            assert_eq!(
                call(|o, e| run_adr_renumber_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_adr_renumber_command(
                &["--root", &ds, "--base", "HEAD", "1", "2"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_adr_renumber_command(
                &["--root", &ds, "--file", "docs/adr/0002-x.md", "2", "3"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_adr_renumber_command(&["--root", &ds, "9", "10"], &dir, o, e)).0,
            ExitCode::Error
        );

        for bad in [
            &["--root"][..],
            &["--window"],
            &["--window", "0"],
            &["--bad"],
        ] {
            assert_eq!(
                call(|o, e| run_drift_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_drift_command(&["--root", &ds, "--window", "10"], &dir, o, e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_drift_command(&["--root", &ds, "--json"], &dir, o, e)).0,
            ExitCode::Ok
        );

        for bad in [&[][..], &["--root"], &["--bad"], &["cited"]] {
            assert_eq!(
                call(|o, e| run_documents_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_documents_command(&["cited", "--root", &ds, "AGENTS.md"], &dir, o, e))
                .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_documents_command(&["stale", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_documents_command(&["prunable", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_documents_command(&["passed", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_documents_command(&["expire", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );

        for bad in [&["--root"][..], &["--plugin"], &["--bad"]] {
            assert_eq!(
                call(|o, e| run_plugin_pin_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_plugin_pin_command(&["--root", &ds, "--plugin", &ds], &dir, o, e)).0,
            ExitCode::Error
        );
        let (pin_code, pin_out, pin_err) =
            call(|o, e| run_plugin_pin_command(&["--root", &ds], &dir, o, e));
        assert_eq!(pin_code, ExitCode::Error);
        assert!(
            pin_out.contains("no plugin recorded") || pin_err.contains("no plugin recorded"),
            "expected 'no plugin recorded' message, got stdout={pin_out:?} stderr={pin_err:?}"
        );

        for bad in [
            &[][..],
            &["unknown"],
            &["bump", "--repo"],
            &["bump", "--notes"],
            &["bump", "--bad"],
            &["check"],
            &["check", "--remote"],
            &["check", "--main"],
            &["check", "--repo"],
            &["check", "--bad"],
            &["publish-check"],
            &["publish-check", "--root"],
            &["publish-check", "--bad"],
        ] {
            assert_eq!(
                call(|o, e| run_release_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_release_command(
                &["bump", "--repo", &ds, "--notes", "0.1.0"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_release_command(&["bump", "--repo", &ds, "--existing"], &dir, o, e)).0,
            ExitCode::Error
        );
        assert_eq!(
            call(|o, e| run_release_command(&["bump", "--repo", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_release_command(
                &[
                    "check", "v0.1.0", "--local", "--main", "main", "--repo", &ds
                ],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_release_command(
                &["check", "v9.9.9", "--remote", "origin", "--repo", &ds],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Error
        );
        assert_eq!(
            call(|o, e| run_release_command(
                &[
                    "publish-check",
                    "missing.json",
                    "--root",
                    &ds,
                    "--before-resume"
                ],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Usage
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_companions_preflight_split_route_merge_and_drain() {
        let dir = temp_dir("wf");
        let ds = dir.to_string_lossy().into_owned();
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join("docs/process")).is_ok());
        assert!(fs::create_dir_all(dir.join(".scratch/demo/issues")).is_ok());
        assert!(
            fs::write(
                dir.join("docs/process/binding.md"),
                "# B\n\n## Entry points\n\n| Name | Command |\n| --- | --- |\n| check | `true` |\n| check-deep | `true` |\n",
            )
            .is_ok()
        );
        let hooks_dir = dir.join(".git/hooks");
        assert!(fs::create_dir_all(&hooks_dir).is_ok());
        for hook in ["pre-commit", "commit-msg"] {
            let hp = hooks_dir.join(hook);
            assert!(
                fs::write(
                    &hp,
                    format!(
                        "#!/bin/sh\nif [ -n \"${{RATCHET_HOOK_PROBE:-}}\" ]; then printf \"%s\\n\" \"{hook}\" > \"$RATCHET_HOOK_PROBE\"; exit 0; fi\nexit 0\n"
                    ),
                )
                .is_ok()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert!(fs::set_permissions(&hp, fs::Permissions::from_mode(0o755)).is_ok());
            }
        }
        let tref = ".scratch/demo/issues/01-demo.md";
        assert!(fs::write(
            dir.join(tref),
            "# Demo\n\n**Status:** `ready-for-agent`\n\n## Intent & Invariants\n\nEnsure everything works cleanly with full verification and zero regressions.\n\n## Acceptance criteria\n\n- [ ] One\n- [ ] Two\n",
        ).is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        for bad in [
            &["--home"][..],
            &["--root"],
            &["--plugin-dir"],
            &["--plugin-dir", "bad"],
            &["--plugin-dir", "=x"],
            &["--bad"],
        ] {
            assert_eq!(
                call(|o, e| run_companions_command(bad, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_companions_command(
                &[
                    "--check",
                    "--home",
                    &ds,
                    "--root",
                    &ds,
                    "--plugin-dir",
                    &format!("pstack={ds}")
                ],
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        for flag in ["--preamble", "--roles", "--config", "--discover", "--json"] {
            assert_eq!(
                call(|o, e| run_companions_command(&[flag, "--home", &ds, "--root", &ds], o, e)).0,
                ExitCode::Ok
            );
        }
        assert_eq!(
            call(|o, e| run_companions_command(&["--require-installed", "--home", &ds], o, e)).0,
            ExitCode::Error
        );

        for bad in [&[][..], &["--root"], &["--base"], &["--branch"], &["--bad"]] {
            assert_eq!(
                call(|o, e| run_feature_preflight_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_feature_preflight_command(
                &[tref, "--root", &ds, "--base", "main"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_feature_preflight_command(
                &[tref, "--root", &ds, "--branch", "main"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Error
        );

        let plan_p = dir.join("plan.json");
        let ps = plan_p.to_string_lossy().into_owned();
        assert!(
            fs::write(
                &plan_p,
                r#"{"parts":[{"title":"A","promises":["One"]},{"title":"B","promises":["Two"]}]}"#
            )
            .is_ok()
        );
        for bad in [
            &[][..],
            &["--root"],
            &["--plan"],
            &["--bad"],
            &["check", tref],
        ] {
            assert_eq!(
                call(|o, e| run_split_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_split_command(
                &["check", tref, "--plan", &ps, "--root", &ds, "--offline"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_split_command(
                &["apply", tref, "--plan", &ps, "--root", &ds],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_split_command(
                &["check", tref, "--plan", "missing.json", "--root", &ds],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Usage
        );
        assert!(fs::write(&plan_p, r#"{"parts":[]}"#).is_ok());
        assert_eq!(
            call(|o, e| run_split_command(
                &["check", tref, "--plan", &ps, "--root", &ds],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Error
        );
        let _ = fs::remove_file(&plan_p);

        for bad in [&["--root"][..], &["--decline"], &["--repo"], &["--bad"]] {
            assert_eq!(
                call(|o, e| run_route_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_route_command(
                &["--root", &ds, "--offline", "--fast", "--summary"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_route_command(
                &["--root", &ds, "--fleet", "--repo", &ds, "--json"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_route_command(&["--root", &ds, "--decline", "drift"], &dir, o, e)).0,
            ExitCode::Usage
        );

        for bad in [
            &[][..],
            &["--root"],
            &["--bad"],
            &["--deep", "b"],
            &["--records", "b"],
        ] {
            assert_eq!(
                call(|o, e| run_merge_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_merge_command(&["--deep", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_merge_command(&["--records", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );

        for bad in [
            &[][..],
            &["--root"],
            &["--concurrency"],
            &["--concurrency", "0"],
            &["--outcome"],
            &["--outcome", "bad"],
            &["--reason"],
            &["--result"],
            &["--plan"],
            &["--drain"],
            &["--bad"],
        ] {
            assert_eq!(
                call(|o, e| run_drain_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_drain_command(
                &[
                    "plan",
                    "--root",
                    &ds,
                    "--concurrency",
                    "2",
                    "--offline",
                    "--outcome",
                    "waits",
                    "--reason",
                    "r",
                    "--drain",
                    "tok",
                    "--all",
                    "--final",
                    "--take-over"
                ],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_drain_command(
                &[
                    "quarantine",
                    tref,
                    "--root",
                    &ds,
                    "--result",
                    "missing.json"
                ],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Usage
        );
        assert_eq!(
            call(|o, e| run_drain_command(
                &["split", tref, "--root", &ds, "--plan", "missing.json"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Usage
        );

        let (lt_false, lt_out, _) =
            call(|o, _| run_lane_command(&["--touches", "HEAD", "nonexistent-prefix/"], &dir, o));
        assert_eq!(lt_false, ExitCode::Ok);
        assert_eq!(lt_out.trim(), "false");

        let _ = fs::create_dir_all(dir.join("docs/adr"));
        let _ = fs::write(dir.join("docs/adr/0009-solo.md"), "# 0009\n");
        let (ar_ok, ar_out, _) =
            call(|o, e| run_adr_renumber_command(&["9", "10", "--root", &ds], &dir, o, e));
        assert_eq!(ar_ok, ExitCode::Ok);
        assert!(ar_out.contains("no citations updated"));

        let drift_dir = dir.join("drift_repo");
        let _ = fs::create_dir_all(&drift_dir);
        let drift_s = drift_dir.to_string_lossy().into_owned();
        let git_in = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .args(args)
                .current_dir(&drift_dir)
                .output();
        };
        git_in(&["init", "-q"]);
        git_in(&["config", "user.email", "t@e"]);
        git_in(&["config", "user.name", "t"]);
        let _ = fs::create_dir_all(drift_dir.join("src"));
        for idx in 0..7 {
            let _ = fs::write(drift_dir.join("src/hot.py"), format!("x = {idx}\n"));
            git_in(&["add", "-A"]);
            git_in(&["commit", "-q", "-m", &format!("feat: c{idx}")]);
        }
        let (drift_code, drift_out, _) =
            call(|o, e| run_drift_command(&["--root", &drift_s], &drift_dir, o, e));
        assert_eq!(drift_code, ExitCode::Ok);
        assert!(drift_out.contains("structural-drift"));

        let _ = fs::create_dir_all(drift_dir.join("docs/concepts"));
        let _ = fs::write(
            drift_dir.join("docs/concepts/page.md"),
            "See `src/hot.py:missing_sym` and `src/nope.py`.\n",
        );
        let (cited_code, cited_out, _) = call(|o, e| {
            run_documents_command(
                &["cited", "docs/concepts/page.md", "--root", &drift_s],
                &drift_dir,
                o,
                e,
            )
        });
        assert_eq!(cited_code, ExitCode::Error);
        assert!(cited_out.contains("missing_sym"));

        git_in(&["add", "docs/concepts/page.md"]);
        git_in(&["commit", "-q", "-m", "docs: cite"]);
        let _ = fs::write(drift_dir.join("src/hot.py"), "x = 99\n");
        git_in(&["add", "src/hot.py"]);
        git_in(&["commit", "-q", "-m", "feat: touch hot"]);
        let (stale_code, stale_out, _) =
            call(|o, e| run_documents_command(&["stale", "--root", &drift_s], &drift_dir, o, e));
        assert_eq!(stale_code, ExitCode::Ok);
        assert!(stale_out.contains("docs/concepts/page.md\tsrc/hot.py"));

        let nongit =
            std::env::temp_dir().join(format!("ratchet-nongit-docs-{}", std::process::id()));
        let _ = fs::create_dir_all(&nongit);
        let nongit_s = nongit.to_string_lossy().into_owned();
        let (passed_code, _, _) =
            call(|o, e| run_documents_command(&["passed", "--root", &nongit_s], &nongit, o, e));
        assert_eq!(passed_code, ExitCode::Error);
        let _ = fs::remove_dir_all(&nongit);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cli_parity_commands_cover_telemetry_app_types_runtime_criteria_and_publish_check() {
        struct BadReader;
        impl std::io::Read for BadReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        let dir = temp_dir("parity");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::write(dir.join("README.md"), "# Demo\n");
        git_ok(&dir, &["add", "-A"]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);
        let ds = dir.to_string_lossy().into_owned();

        // telemetry-sink usage & error paths
        for bad in [
            &[][..],
            &["--service"],
            &["--require"],
            &["--wait"],
            &["--wait", "bad"],
            &["--port"],
            &["--port", "bad"],
            &["--telemetry-dir"],
            &["--bogus"],
            &["--service", "s", "--require", "nope", "--", "true"],
            &["--service", "s"],
        ] {
            assert_eq!(
                call(|o, e| run_telemetry_sink_command(bad, &dir, o, e)).0,
                ExitCode::Usage,
                "bad telemetry-sink: {bad:?}"
            );
        }
        let tdir = dir.join("tel").to_string_lossy().into_owned();
        let (ts_fail, ts_out, _) = call(|o, e| {
            run_telemetry_sink_command(
                &[
                    "--service",
                    "svc",
                    "--require",
                    "traces",
                    "--wait",
                    "0",
                    "--port",
                    "0",
                    "--telemetry-dir",
                    &tdir,
                    "--",
                    "true",
                ],
                &dir,
                o,
                e,
            )
        });
        assert_eq!(ts_fail, ExitCode::Error);
        assert!(ts_out.contains("nothing arrived"));

        // application-types
        let (at_all, at_out, _) = call(|o, e| run_application_types_command(&[], o, e));
        assert_eq!(at_all, ExitCode::Ok);
        assert!(at_out.contains("service:"));
        let (at_cli, at_cli_out, _) = call(|o, e| run_application_types_command(&["cli"], o, e));
        assert_eq!(at_cli, ExitCode::Ok);
        assert!(at_cli_out.contains("starts and answers: applies"));
        assert_eq!(
            call(|o, e| run_application_types_command(&["--bad"], o, e)).0,
            ExitCode::Usage
        );
        assert_eq!(
            call(|o, e| run_application_types_command(&["bogus"], o, e)).0,
            ExitCode::Usage
        );

        // run-time
        for bad in [&[][..], &["--root"], &["--branch"], &["--bad"], &["nope"]] {
            assert_eq!(
                call(|o, e| run_run_time_command(bad, &dir, o, e)).0,
                ExitCode::Usage
            );
        }
        assert_eq!(
            call(|o, e| run_run_time_command(
                &["start", "--root", &ds, "--branch", "feat/x"],
                &dir,
                o,
                e
            ))
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            call(|o, e| run_run_time_command(&["end", "--root", &ds], &dir, o, e)).0,
            ExitCode::Ok
        );
        let (rt_c, rt_o, _) =
            call(|o, e| run_run_time_command(&["line", "--root", &ds], &dir, o, e));
        assert_eq!(rt_c, ExitCode::Ok);
        assert!(rt_o.contains("run time:"));

        // criteria-digest (file, absolute file, stdin, missing heading, errors)
        let body_path = dir.join("spec.md");
        let _ = fs::write(&body_path, "## Criteria\n- pass\n");
        let abs_spec = body_path.to_string_lossy().into_owned();
        let mut empty = std::io::empty();
        for bad in [&[][..], &["--bad"], &["## A", "f1", "f2"]] {
            let mut out = Vec::new();
            let mut err = Vec::new();
            assert_eq!(
                run_criteria_digest_command(bad, &dir, &mut empty, &mut out, &mut err),
                ExitCode::Usage
            );
        }
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run_criteria_digest_command(
                &["## Criteria", "spec.md"],
                &dir,
                &mut empty,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert_eq!(String::from_utf8_lossy(&out).trim().len(), 40);
        out.clear();
        assert_eq!(
            run_criteria_digest_command(
                &["## Criteria", &abs_spec],
                &dir,
                &mut empty,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert_eq!(
            run_criteria_digest_command(
                &["## Criteria", "no-such.md"],
                &dir,
                &mut empty,
                &mut out,
                &mut err
            ),
            ExitCode::Usage
        );
        let mut cursor = std::io::Cursor::new(b"## Criteria\n- pass\n");
        out.clear();
        assert_eq!(
            run_criteria_digest_command(&["## Criteria"], &dir, &mut cursor, &mut out, &mut err),
            ExitCode::Ok
        );
        let mut cursor2 = std::io::Cursor::new(b"## Other\n- x\n");
        assert_eq!(
            run_criteria_digest_command(&["## Missing"], &dir, &mut cursor2, &mut out, &mut err),
            ExitCode::Unjudged
        );
        let mut bad_r = BadReader;
        assert_eq!(
            run_criteria_digest_command(&["## Criteria"], &dir, &mut bad_r, &mut out, &mut err),
            ExitCode::Usage
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
