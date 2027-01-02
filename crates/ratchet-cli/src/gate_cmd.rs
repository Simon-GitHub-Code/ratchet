use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::gates::{
    BUILTIN_GATES, ChangeSizeOptions, CommentsRecordsOptions, CommitsOptions,
    DEFAULT_SNAPSHOT_GROUP, DiffGateOptions, FlagsOptions, GateOutcome, GuardDiffOptions,
    LoweredOptions, SetCeilingsOptions, SettingsMode, SimpleDate, SnapshotMode, SnapshotsOptions,
    comments_listed_files, run_change_size, run_change_size_set, run_comments, run_comments_files,
    run_comments_records, run_commits, run_flags, run_guard_diff, run_hooks_install,
    run_hooks_installed, run_markers, run_pins, run_prose, run_ratchet_lowered, run_settings,
    run_snapshots, run_suppressions, run_waivers,
};
use ratchet_core::{ExitCode, JsonValue};

fn take_val<'a>(
    args: &[&'a str],
    idx: usize,
    flag: &str,
    gate: &str,
    stderr: &mut dyn Write,
) -> Option<&'a str> {
    if let Some(val) = args.get(idx + 1) {
        Some(*val)
    } else {
        let _ = writeln!(stderr, "ratchet gate {gate}: {flag} requires a value");
        None
    }
}

fn emit_outcome(outcome: &GateOutcome, json_mode: bool, stdout: &mut dyn Write) -> ExitCode {
    let written = if json_mode {
        writeln!(stdout, "{}", outcome.to_json())
    } else {
        write!(stdout, "{}", outcome.format_text())
    };
    if written.is_err() || !outcome.passed {
        ExitCode::Error
    } else {
        ExitCode::Ok
    }
}

fn render_help() -> String {
    let mut out = String::from(
        "Usage: ratchet gate <name> [args...]\n       ratchet gate --list [--json]\n       ratchet gate --help\n\nBuilt-in zero-dependency gates:\n",
    );
    for gate in BUILTIN_GATES {
        out.push_str("  ");
        out.push_str(gate.name);
        let pad = 18_usize.saturating_sub(gate.name.len());
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str(gate.summary);
        out.push('\n');
    }
    out
}

fn render_list(json_mode: bool) -> String {
    if json_mode {
        let items: Vec<JsonValue> = BUILTIN_GATES
            .iter()
            .map(|g| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(String::from(g.name))),
                    (String::from("usage"), JsonValue::Str(String::from(g.usage))),
                    (
                        String::from("summary"),
                        JsonValue::Str(String::from(g.summary)),
                    ),
                ])
            })
            .collect();
        let mut rendered = JsonValue::Array(items).to_json();
        rendered.push('\n');
        rendered
    } else {
        let mut out = String::new();
        for gate in BUILTIN_GATES {
            out.push_str(gate.name);
            out.push('\n');
        }
        out
    }
}

fn maybe_gate_help(gate: &str, args: &[&str], stdout: &mut dyn Write) -> bool {
    if args.iter().any(|&a| a == "-h" || a == "--help") {
        for info in BUILTIN_GATES.iter().filter(|g| g.name == gate) {
            let _ = writeln!(
                stdout,
                "Usage: ratchet gate {}\n\n{}",
                info.usage, info.summary
            );
        }
        true
    } else {
        false
    }
}

fn run_commits_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("commits", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = CommitsOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "commits", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "commits", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--message-file" => {
                let Some(val) = take_val(args, i, "--message-file", "commits", stderr) else {
                    return ExitCode::Usage;
                };
                opts.message_file = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate commits: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&run_commits(&root, &opts), json_mode, stdout)
}

fn run_flags_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("flags", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = FlagsOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "flags", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "flags", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--used-in" => {
                let Some(val) = take_val(args, i, "--used-in", "flags", stderr) else {
                    return ExitCode::Usage;
                };
                opts.used_in.push(val.to_owned());
                i += 2;
            }
            "--today" => {
                let Some(val) = take_val(args, i, "--today", "flags", stderr) else {
                    return ExitCode::Usage;
                };
                let Some(date) = SimpleDate::parse_iso(val) else {
                    let _ = writeln!(stderr, "ratchet gate flags: invalid --today date '{val}'");
                    return ExitCode::Usage;
                };
                opts.today = Some(date);
                i += 2;
            }
            "--expired" => {
                opts.expired = true;
                i += 1;
            }
            "--changed" => {
                opts.changed = true;
                i += 1;
            }
            "--temporary" => {
                opts.temporary = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet gate flags: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&run_flags(&root, &opts), json_mode, stdout)
}

fn run_root_only_cmd(
    gate: &str,
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    runner: fn(&Path) -> GateOutcome,
) -> ExitCode {
    if maybe_gate_help(gate, args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", gate, stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet gate {gate}: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&runner(&root), json_mode, stdout)
}

fn run_diff_gate_cmd(
    gate: &str,
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    runner: fn(&Path, &DiffGateOptions) -> GateOutcome,
) -> ExitCode {
    if maybe_gate_help(gate, args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = DiffGateOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", gate, stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", gate, stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--staged" => {
                opts.staged = true;
                i += 1;
            }
            "--today" if gate == "markers" => {
                let Some(val) = take_val(args, i, "--today", gate, stderr) else {
                    return ExitCode::Usage;
                };
                let Some(date) = SimpleDate::parse_iso(val) else {
                    let _ = writeln!(stderr, "ratchet gate {gate}: invalid --today date '{val}'");
                    return ExitCode::Usage;
                };
                opts.today = Some(date);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet gate {gate}: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&runner(&root, &opts), json_mode, stdout)
}

fn run_prose_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("prose", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut base: Option<String> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "prose", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "prose", stderr) else {
                    return ExitCode::Usage;
                };
                base = Some(val.to_owned());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet gate prose: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&run_prose(&root, base.as_deref()), json_mode, stdout)
}

fn run_lowered_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("ratchet-lowered", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = LoweredOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "ratchet-lowered", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "ratchet-lowered", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--file" => {
                let Some(val) = take_val(args, i, "--file", "ratchet-lowered", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut opts.file);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate ratchet-lowered: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&run_ratchet_lowered(&root, &opts), json_mode, stdout)
}

fn run_guard_diff_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("guard-diff", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = GuardDiffOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "guard-diff", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "guard-diff", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--summary" => {
                let Some(val) = take_val(args, i, "--summary", "guard-diff", stderr) else {
                    return ExitCode::Usage;
                };
                opts.summary = Some(PathBuf::from(val));
                i += 2;
            }
            "--annotate" => {
                opts.annotate = true;
                i += 1;
            }
            "--fail-if-present" => {
                opts.fail_if_present = true;
                i += 1;
            }
            "--fail-unless-additive" => {
                opts.fail_unless_additive = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate guard-diff: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&run_guard_diff(&root, &opts), json_mode, stdout)
}

fn take_usize_val(
    args: &[&str],
    idx: usize,
    flag: &str,
    gate: &str,
    stderr: &mut dyn Write,
) -> Option<usize> {
    let val = take_val(args, idx, flag, gate, stderr)?;
    if let Ok(n) = val.parse::<usize>() {
        Some(n)
    } else {
        let _ = writeln!(
            stderr,
            "ratchet gate {gate}: invalid {flag} value '{val}' (expected non-negative integer)"
        );
        None
    }
}

fn take_non_neg_f64_val(
    args: &[&str],
    idx: usize,
    flag: &str,
    gate: &str,
    stderr: &mut dyn Write,
) -> Option<f64> {
    let val = take_val(args, idx, flag, gate, stderr)?;
    if let Ok(n) = val.parse::<f64>()
        && n.is_finite()
        && n >= 0.0
    {
        Some(n)
    } else {
        let _ = writeln!(
            stderr,
            "ratchet gate {gate}: invalid {flag} value '{val}' (expected non-negative number)"
        );
        None
    }
}

fn run_change_size_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("change-size", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = ChangeSizeOptions::default();
    let mut set_mode = false;
    let mut set_opts = SetCeilingsOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "change-size", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "change-size", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--set" => {
                set_mode = true;
                i += 1;
            }
            "--decision-points" => {
                let Some(n) = take_usize_val(args, i, "--decision-points", "change-size", stderr)
                else {
                    return ExitCode::Usage;
                };
                set_opts.decision_points = Some(n);
                i += 2;
            }
            "--cognitive-delta" => {
                let Some(n) = take_usize_val(args, i, "--cognitive-delta", "change-size", stderr)
                else {
                    return ExitCode::Usage;
                };
                set_opts.cognitive_delta = Some(n);
                i += 2;
            }
            "--halstead-bugs-delta" => {
                let Some(n) =
                    take_non_neg_f64_val(args, i, "--halstead-bugs-delta", "change-size", stderr)
                else {
                    return ExitCode::Usage;
                };
                set_opts.halstead_bugs_delta = Some(n);
                i += 2;
            }
            "--architecture-parts" => {
                let Some(n) =
                    take_usize_val(args, i, "--architecture-parts", "change-size", stderr)
                else {
                    return ExitCode::Usage;
                };
                set_opts.architecture_parts = Some(n);
                i += 2;
            }
            "--enforce-pre-deployed" => {
                opts.enforce_pre_deployed = true;
                i += 1;
            }
            "--strict" => {
                opts.strict = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate change-size: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    if set_mode {
        return match run_change_size_set(&root, &set_opts) {
            Ok(outcome) => emit_outcome(&outcome, json_mode, stdout),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet gate change-size: {err}");
                ExitCode::Usage
            }
        };
    }
    emit_outcome(&run_change_size(&root, &opts), json_mode, stdout)
}

fn run_snapshots_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("snapshots", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut group = String::from(DEFAULT_SNAPSHOT_GROUP);
    let mut write_flag = false;
    let mut check_flag = false;
    let mut digest_flag = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "snapshots", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--group" => {
                let Some(val) = take_val(args, i, "--group", "snapshots", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut group);
                i += 2;
            }
            "--write" => {
                write_flag = true;
                i += 1;
            }
            "--check" => {
                check_flag = true;
                i += 1;
            }
            "--digest" => {
                digest_flag = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate snapshots: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    if write_flag == check_flag {
        let _ = writeln!(
            stderr,
            "ratchet gate snapshots: specify exactly one of --write or --check"
        );
        return ExitCode::Usage;
    }
    let mode = if write_flag {
        SnapshotMode::Write
    } else {
        SnapshotMode::Check
    };
    emit_outcome(
        &run_snapshots(
            &root,
            &SnapshotsOptions {
                group,
                mode,
                digest: digest_flag,
            },
        ),
        json_mode,
        stdout,
    )
}

fn run_settings_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("settings", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut write_flag = false;
    let mut check_flag = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "settings", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--write" => {
                write_flag = true;
                i += 1;
            }
            "--check" => {
                check_flag = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate settings: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    if write_flag && check_flag {
        let _ = writeln!(
            stderr,
            "ratchet gate settings: --write and --check cannot be combined"
        );
        return ExitCode::Usage;
    }
    let mode = if write_flag {
        SettingsMode::Write
    } else {
        SettingsMode::Check
    };
    emit_outcome(&run_settings(&root, mode), json_mode, stdout)
}

fn run_hooks_install_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("hooks-install", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut force = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "hooks-install", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate hooks-install: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    emit_outcome(&run_hooks_install(&root, force), json_mode, stdout)
}

fn run_comments_cmd(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("comments", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = DiffGateOptions::default();
    let mut json_mode = false;
    let mut list_files = false;
    let mut changed = false;
    let mut record = false;
    let mut paths: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = take_val(args, i, "--root", "comments", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = take_val(args, i, "--base", "comments", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base = Some(val.to_owned());
                i += 2;
            }
            "--staged" => {
                opts.staged = true;
                i += 1;
            }
            "--changed" => {
                changed = true;
                i += 1;
            }
            "--record" => {
                record = true;
                i += 1;
            }
            "--files" => {
                list_files = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                let _ = writeln!(
                    stderr,
                    "ratchet gate comments: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
            pos => {
                paths.push((*pos).to_owned());
                i += 1;
            }
        }
    }
    if list_files {
        for path in comments_listed_files(&root) {
            let _ = write!(stdout, "{path}\0");
        }
        return ExitCode::Ok;
    }
    let mut piped = String::new();
    let _ = stdin.read_to_string(&mut piped);
    let outcome = if !piped.trim().is_empty() || record {
        run_comments_records(
            &root,
            &piped,
            &CommentsRecordsOptions {
                base: opts.base,
                changed,
                record,
                paths,
            },
        )
    } else if !paths.is_empty() {
        run_comments_files(&root, &paths, opts.base.as_deref())
    } else {
        run_comments(&root, &opts)
    };
    emit_outcome(&outcome, json_mode, stdout)
}

#[must_use]
fn run_diff_ratchet_cmd(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if maybe_gate_help("diff-ratchet", args, stdout) {
        return ExitCode::Ok;
    }
    let mut root = cwd.to_path_buf();
    let mut opts = ratchet_core::gates::DiffRatchetOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(v) = take_val(args, i, "--root", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(v);
                i += 2;
            }
            "--base" => {
                let Some(v) = take_val(args, i, "--base", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                v.clone_into(&mut opts.base);
                i += 2;
            }
            "--head" => {
                let Some(v) = take_val(args, i, "--head", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                opts.head = Some(v.to_owned());
                i += 2;
            }
            "--cmd" => {
                let Some(v) = take_val(args, i, "--cmd", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                opts.cmd = Some(v.to_owned());
                i += 2;
            }
            "--base-json" => {
                let Some(v) = take_val(args, i, "--base-json", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                opts.base_json = Some(PathBuf::from(v));
                i += 2;
            }
            "--head-json" => {
                let Some(v) = take_val(args, i, "--head-json", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                opts.head_json = Some(PathBuf::from(v));
                i += 2;
            }
            "--enforce-rule" => {
                let Some(v) = take_val(args, i, "--enforce-rule", "diff-ratchet", stderr) else {
                    return ExitCode::Usage;
                };
                opts.enforce_rules.push(v.to_owned());
                i += 2;
            }
            "--shadow" => {
                opts.shadow = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet gate diff-ratchet: unknown flag '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let rep = ratchet_core::gates::run_diff_ratchet(&root, &opts);
    let rendered = if json_mode {
        format!("{}\n", rep.to_json())
    } else {
        rep.format_text()
    };
    let _ = write!(stdout, "{rendered}");
    match rep.exit_code {
        0 => ExitCode::Ok,
        1 => ExitCode::Error,
        _ => ExitCode::Usage,
    }
}

pub fn run_gate_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        [] | ["-h" | "--help" | "help"] => {
            if write!(stdout, "{}", render_help()).is_ok() {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        ["--list"] => {
            if write!(stdout, "{}", render_list(false)).is_ok() {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        ["--list", "--json"] | ["--json", "--list"] => {
            if write!(stdout, "{}", render_list(true)).is_ok() {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        ["commits", rest @ ..] => run_commits_cmd(rest, cwd, stdout, stderr),
        ["flags", rest @ ..] => run_flags_cmd(rest, cwd, stdout, stderr),
        ["pins", rest @ ..] => run_root_only_cmd("pins", rest, cwd, stdout, stderr, run_pins),
        ["markers", rest @ ..] => {
            run_diff_gate_cmd("markers", rest, cwd, stdout, stderr, run_markers)
        }
        ["suppressions", rest @ ..] => {
            run_diff_gate_cmd("suppressions", rest, cwd, stdout, stderr, run_suppressions)
        }
        ["prose", rest @ ..] => run_prose_cmd(rest, cwd, stdout, stderr),
        ["ratchet-lowered", rest @ ..] => run_lowered_cmd(rest, cwd, stdout, stderr),
        ["guard-diff", rest @ ..] => run_guard_diff_cmd(rest, cwd, stdout, stderr),
        ["change-size", rest @ ..] => run_change_size_cmd(rest, cwd, stdout, stderr),
        ["snapshots", rest @ ..] => run_snapshots_cmd(rest, cwd, stdout, stderr),
        ["settings", rest @ ..] => run_settings_cmd(rest, cwd, stdout, stderr),
        ["hooks-installed", rest @ ..] => run_root_only_cmd(
            "hooks-installed",
            rest,
            cwd,
            stdout,
            stderr,
            run_hooks_installed,
        ),
        ["hooks-install", rest @ ..] => run_hooks_install_cmd(rest, cwd, stdout, stderr),
        ["comments", rest @ ..] => run_comments_cmd(rest, cwd, stdin, stdout, stderr),
        ["waivers", rest @ ..] => {
            run_diff_gate_cmd("waivers", rest, cwd, stdout, stderr, run_waivers)
        }
        ["diff-ratchet", rest @ ..] => run_diff_ratchet_cmd(rest, cwd, stdout, stderr),
        [other, ..] => {
            let _ = writeln!(
                stderr,
                "ratchet gate: unknown gate '{other}' (try `ratchet gate --list`)"
            );
            ExitCode::Usage
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use ratchet_core::ExitCode;
    use ratchet_core::gates::BUILTIN_GATES;

    use super::run_gate_command;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct BrokenWriter;

    impl Write for BrokenWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("broken"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn temp_repo(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-cli-gate-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git(cwd: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?} failed");
    }

    fn invoke(args: &[&str], cwd: &Path) -> (ExitCode, String, String) {
        invoke_stdin(args, cwd, "")
    }

    fn invoke_stdin(args: &[&str], cwd: &Path, input: &str) -> (ExitCode, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut reader = input.as_bytes();
        let code = run_gate_command(args, cwd, &mut reader, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap_or_default(),
            String::from_utf8(err).unwrap_or_default(),
        )
    }

    #[test]
    fn gate_help_list_and_unknown_subcommands() {
        let dir = temp_repo("help");
        let (code, out, _) = invoke(&[], &dir);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("Usage: ratchet gate"));

        let (code, out, _) = invoke(&["--help"], &dir);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("commits"));

        let (code, out, _) = invoke(&["--list"], &dir);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("hooks-installed"));
        assert!(out.contains("comments"));

        let (code, out, _) = invoke(&["--list", "--json"], &dir);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.starts_with('['));

        let (code, _, err) = invoke(&["nope"], &dir);
        assert_eq!(code, ExitCode::Usage);
        assert!(err.contains("unknown gate 'nope'"));

        for info in BUILTIN_GATES {
            let (code, out, _) = invoke(&[info.name, "--help"], &dir);
            assert_eq!(code, ExitCode::Ok);
            assert!(out.contains(info.name));
        }

        let mut broken = BrokenWriter;
        let _ = broken.flush();
        let mut err = Vec::new();
        let mut empty = &[][..];
        assert_eq!(
            run_gate_command(&["--help"], &dir, &mut empty, &mut broken, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            run_gate_command(&["--list"], &dir, &mut empty, &mut broken, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            run_gate_command(
                &["--list", "--json"],
                &dir,
                &mut empty,
                &mut broken,
                &mut err
            ),
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn seed_cli_repo(label: &str) -> PathBuf {
        let dir = temp_repo(label);
        git(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::create_dir_all(dir.join("guards"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("README.md"), "# Demo\n");
        let _ = fs::write(dir.join("GLOSSARY.md"), "# Glossary\n");
        let _ = fs::write(dir.join("flags.toml"), "");
        let _ = fs::write(dir.join("quality/thresholds.toml"), "coverage = 80\n");
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "[[group]]\nname = \"tool-config\"\npaths = [\"flags.toml\"]\n",
        );
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "chore(init): seed repo"]);
        dir
    }

    #[test]
    fn gate_cli_dispatches_first_half_of_gates() {
        let dir = seed_cli_repo("dispatch-a");
        let root_str = dir.to_string_lossy().into_owned();
        let msg_file = dir.join("msg.txt");
        let _ = fs::write(&msg_file, "feat(core): add thing\n");
        let msg_str = msg_file.to_string_lossy().into_owned();

        assert_eq!(
            invoke(
                &[
                    "commits",
                    "--root",
                    &root_str,
                    "--base",
                    "main",
                    "--message-file",
                    &msg_str,
                    "--json"
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &[
                    "flags",
                    "--root",
                    &root_str,
                    "--base",
                    "main",
                    "--used-in",
                    "src",
                    "--today",
                    "2026-01-01",
                    "--expired",
                    "--json",
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&["flags", "--changed", "--temporary"], &dir).0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(&["pins", "--root", &root_str, "--json"], &dir).0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &[
                    "markers",
                    "--root",
                    &root_str,
                    "--base",
                    "main",
                    "--staged",
                    "--today",
                    "2026-01-15",
                    "--json",
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &[
                    "suppressions",
                    "--root",
                    &root_str,
                    "--base",
                    "main",
                    "--staged",
                    "--json"
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &["prose", "--root", &root_str, "--base", "main", "--json"],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_cli_dispatches_second_half_of_gates() {
        let dir = seed_cli_repo("dispatch-b");
        let root_str = dir.to_string_lossy().into_owned();
        let summary_file = dir.join("summary.md");
        let summary_str = summary_file.to_string_lossy().into_owned();
        let commands: [&[&str]; 11] = [
            &[
                "ratchet-lowered",
                "--root",
                &root_str,
                "--base",
                "main",
                "--file",
                "quality/thresholds.toml",
                "--json",
            ],
            &[
                "guard-diff",
                "--root",
                &root_str,
                "--base",
                "main",
                "--summary",
                &summary_str,
                "--annotate",
                "--fail-if-present",
                "--json",
            ],
            &[
                "change-size",
                "--root",
                &root_str,
                "--base",
                "main",
                "--enforce-pre-deployed",
                "--strict",
                "--json",
            ],
            &[
                "snapshots",
                "--root",
                &root_str,
                "--group",
                "tool-config",
                "--write",
                "--json",
            ],
            &["snapshots", "--root", &root_str, "--check"],
            &[
                "snapshots",
                "--root",
                &root_str,
                "--group",
                "tool-config",
                "--digest",
                "--write",
                "--json",
            ],
            &["settings", "--root", &root_str, "--write", "--json"],
            &["settings", "--root", &root_str, "--check"],
            &["hooks-install", "--root", &root_str, "--force", "--json"],
            &["hooks-installed", "--root", &root_str, "--json"],
            &[
                "comments", "--root", &root_str, "--base", "main", "--staged", "--json",
            ],
        ];
        for cmd in commands {
            assert_eq!(invoke(cmd, &dir).0, ExitCode::Ok, "cmd {cmd:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_cli_reports_usage_and_write_errors() {
        let dir = temp_repo("usage");
        let usage_cases: [&[&str]; 56] = [
            &["commits", "--root"],
            &["commits", "--base"],
            &["commits", "--message-file"],
            &["commits", "--bad"],
            &["flags", "--root"],
            &["flags", "--base"],
            &["flags", "--used-in"],
            &["flags", "--today"],
            &["flags", "--today", "not-a-date"],
            &["flags", "--bad"],
            &["pins", "--root"],
            &["pins", "--bad"],
            &["markers", "--root"],
            &["markers", "--base"],
            &["markers", "--today"],
            &["markers", "--today", "bad-date"],
            &["markers", "--bad"],
            &["suppressions", "--today", "2026-01-01"],
            &["prose", "--root"],
            &["prose", "--base"],
            &["prose", "--bad"],
            &["ratchet-lowered", "--root"],
            &["ratchet-lowered", "--base"],
            &["ratchet-lowered", "--file"],
            &["ratchet-lowered", "--bad"],
            &["guard-diff", "--root"],
            &["guard-diff", "--base"],
            &["guard-diff", "--summary"],
            &["guard-diff", "--bad"],
            &["change-size", "--root"],
            &["change-size", "--base"],
            &["change-size", "--decision-points"],
            &["change-size", "--decision-points", "abc"],
            &["change-size", "--cognitive-delta"],
            &["change-size", "--cognitive-delta", "abc"],
            &["change-size", "--halstead-bugs-delta"],
            &["change-size", "--halstead-bugs-delta", "-0.5"],
            &["change-size", "--halstead-bugs-delta", "abc"],
            &["change-size", "--architecture-parts"],
            &["change-size", "--architecture-parts", "abc"],
            &["change-size", "--product-files", "5"],
            &["change-size", "--set"],
            &["change-size", "--bad"],
            &["snapshots", "--write", "--check"],
            &["settings", "--write", "--check"],
            &["snapshots"],
            &["snapshots", "--root"],
            &["snapshots", "--group"],
            &["snapshots", "--bad"],
            &["settings", "--root"],
            &["settings", "--bad"],
            &["hooks-install", "--root"],
            &["hooks-install", "--bad"],
            &["comments", "--root"],
            &["comments", "--base"],
            &["comments", "--bad"],
        ];
        for case in usage_cases {
            assert_eq!(invoke(case, &dir).0, ExitCode::Usage, "case {case:?}");
        }
        let _ = fs::write(dir.join("tracked.rs"), "fn f() {}\n");
        let _ = fs::write(dir.join("bad.rs"), "fn f() {} // prose comment\n");
        assert_eq!(
            invoke(
                &["comments", "--files", "--root", &dir.to_string_lossy()],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &["comments", "--changed", "--root", &dir.to_string_lossy()],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &["comments", "--root", &dir.to_string_lossy(), "bad.rs"],
                &dir
            )
            .0,
            ExitCode::Error
        );
        let (doc_code, doc_out, _) = invoke_stdin(
            &["comments", "--root", &dir.to_string_lossy(), "tracked.rs"],
            &dir,
            "tracked.rs\t1\tdoc\tmodule doc\n",
        );
        assert_eq!(doc_code, ExitCode::Error);
        assert!(doc_out.contains("doc comment"));
        assert!(doc_out.contains("comments: red"));

        assert_eq!(
            invoke(
                &[
                    "guard-diff",
                    "--fail-unless-additive",
                    "--root",
                    &dir.to_string_lossy()
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &[
                    "change-size",
                    "--set",
                    "--decision-points",
                    "10",
                    "--cognitive-delta",
                    "25",
                    "--halstead-bugs-delta",
                    "1.5",
                    "--architecture-parts",
                    "2",
                    "--root",
                    &dir.to_string_lossy(),
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &[
                    "comments",
                    "--changed",
                    "--record",
                    "--root",
                    &dir.to_string_lossy()
                ],
                &dir
            )
            .0,
            ExitCode::Error
        );
        let mut broken = BrokenWriter;
        let _ = broken.flush();
        let mut err = Vec::new();
        let mut empty = &[][..];
        assert_eq!(
            run_gate_command(&["pins"], &dir, &mut empty, &mut broken, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            invoke(&["waivers", "--root", &dir.to_string_lossy()], &dir).0,
            ExitCode::Ok
        );
        let _ = fs::write(dir.join("dr_b.json"), "[]\n");
        let _ = fs::write(
            dir.join("dr_h.json"),
            "[{\"rule\":\"r1\",\"file\":\"a.rs\",\"definition\":\"f\",\"line\":1}]\n",
        );
        let root_s = dir.to_string_lossy().into_owned();
        assert_eq!(invoke(&["diff-ratchet", "--help"], &dir).0, ExitCode::Ok);
        assert_eq!(
            invoke(
                &[
                    "diff-ratchet",
                    "--root",
                    &root_s,
                    "--base",
                    "HEAD",
                    "--base-json",
                    "dr_b.json",
                    "--head-json",
                    "dr_h.json",
                    "--shadow",
                    "--json",
                ],
                &dir
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke(
                &[
                    "diff-ratchet",
                    "--root",
                    &root_s,
                    "--base-json",
                    "dr_b.json",
                    "--head-json",
                    "dr_h.json",
                    "--enforce-rule",
                    "r1",
                ],
                &dir
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke(&["diff-ratchet", "--root", &root_s], &dir).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke(&["diff-ratchet", "--head", "HEAD", "--cmd", "true"], &dir).0,
            ExitCode::Usage
        );
        for bad in [
            &["diff-ratchet", "--root"][..],
            &["diff-ratchet", "--base"][..],
            &["diff-ratchet", "--head"][..],
            &["diff-ratchet", "--cmd"][..],
            &["diff-ratchet", "--base-json"][..],
            &["diff-ratchet", "--head-json"][..],
            &["diff-ratchet", "--enforce-rule"][..],
            &["diff-ratchet", "--bogus"][..],
        ] {
            assert_eq!(invoke(bad, &dir).0, ExitCode::Usage);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
