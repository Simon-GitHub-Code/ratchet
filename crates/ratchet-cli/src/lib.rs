use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ratchet_core::migrate::migrate_directory;
use ratchet_core::runner::{
    CheckFilter, CommandExecutor, SystemExecutor, create_dispute, evaluate_merge_ready,
    list_disputes, recommend_next, run_audit, run_bites, run_doctor, run_gates, run_status,
    run_watch_ci,
};
use ratchet_core::{CONFIG_FILENAME, ExitCode, JsonValue, RatchetConfig, TARGET, VERSION};
use ratchet_guards::{HookEvent, PROTOCOL_VERSION, RuntimeFormat, run_hook};

const HELP_TEXT: &str = "\
Usage: ratchet <command>

Commands:
  hook <event> [--format <fmt>]            Run guard hook reading JSON from stdin
  check [--tier <0|1|2>] [--gate <n>] [--json]  Run gates from ratchet.toml
  check-push [--json]                      Run Tier 0 and Tier 1 pre-push gates
  check-deep [--json]                      Run Tier 2 deep gates
  bite [--gate <name>] [--list]            Run or list quality/bites.toml proofs
  merge-ready [--base <r>] [--head <r>] [--json]  Check merge policy and guard paths
  watch-ci [--branch <b>] [--repo <r>]     Inspect or watch CI runs via gh
  next                                     Recommend the single next repository action
  audit [--json]                           Validate ratchet.toml, guards, and bites
  doctor [--json]                          Check environment and configuration health
  status [--json]                          Show concise repository ratchet status
  dispute [--list | --new <s> --reason <t>]  List or create dispute records
  docs [--write]                           Render read-only binding.md from ratchet.toml
  migrate [--apply] [--from <d>] [--output <p>]  Migrate legacy files to ratchet.toml
  version [--json]                         Print CLI version and target
  self-check                               Verify built-in guard protocol
  help                                     Show this help message

Events:
  pre-tool, post-tool, stop, session-start, subagent-start

Formats:
  auto, claude, antigravity, codex, grok, pi, opencode, v2

Options:
  -V, --version                            Print CLI version and target
  -h, --help                               Show this help message";

#[must_use]
pub fn version_json() -> String {
    JsonValue::Object(vec![
        (
            String::from("name"),
            JsonValue::Str(String::from("ratchet")),
        ),
        (
            String::from("version"),
            JsonValue::Str(String::from(VERSION)),
        ),
        (String::from("target"), JsonValue::Str(String::from(TARGET))),
        (
            String::from("protocol"),
            JsonValue::U64(u64::from(PROTOCOL_VERSION)),
        ),
    ])
    .to_json()
}

fn write_line(writer: &mut dyn Write, text: &str) -> ExitCode {
    if writeln!(writer, "{text}").is_ok() {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn write_text(writer: &mut dyn Write, text: &str) -> ExitCode {
    if write!(writer, "{text}").is_ok() {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn emit_self_check(ok: bool, stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    if ok {
        write_line(
            stdout,
            &format!("ratchet: self-check ok ({VERSION}, protocol v{PROTOCOL_VERSION})"),
        )
    } else {
        let _ = writeln!(stderr, "ratchet: self-check failed");
        ExitCode::Error
    }
}

fn load_config_or_err(cwd: &Path, stderr: &mut dyn Write) -> Option<RatchetConfig> {
    match RatchetConfig::load(&cwd.join(CONFIG_FILENAME)) {
        Ok(cfg) => Some(cfg),
        Err(err) => {
            let _ = writeln!(stderr, "ratchet: {err}");
            None
        }
    }
}

fn run_hook_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some((event_arg, rest)) = args.split_first() else {
        let _ = writeln!(stderr, "ratchet hook: missing event (try --help)");
        return ExitCode::Usage;
    };
    let Some(event) = HookEvent::from_cli_arg(event_arg) else {
        let _ = writeln!(stderr, "ratchet hook: unknown event '{event_arg}'");
        return ExitCode::Usage;
    };
    let mut format = RuntimeFormat::Auto;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i];
        if arg == "--format" {
            let Some(val) = rest.get(i + 1) else {
                let _ = writeln!(stderr, "ratchet hook: --format requires a value");
                return ExitCode::Usage;
            };
            let Some(parsed) = RuntimeFormat::parse(val) else {
                let _ = writeln!(stderr, "ratchet hook: unknown format '{val}'");
                return ExitCode::Usage;
            };
            format = parsed;
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--format=") {
            let Some(parsed) = RuntimeFormat::parse(val) else {
                let _ = writeln!(stderr, "ratchet hook: unknown format '{val}'");
                return ExitCode::Usage;
            };
            format = parsed;
            i += 1;
        } else {
            let _ = writeln!(stderr, "ratchet hook: unexpected argument '{arg}'");
            return ExitCode::Usage;
        }
    }
    let mut input = String::new();
    if stdin.read_to_string(&mut input).is_err() {
        let _ = writeln!(stderr, "ratchet hook: failed to read stdin");
        return ExitCode::Error;
    }
    let rendered = run_hook(event, &input, format, cwd);
    if rendered.is_empty() {
        ExitCode::Ok
    } else {
        write_line(stdout, &rendered)
    }
}

fn run_check_command(
    args: &[&str],
    default_tiers: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut tier_override: Option<String> = None;
    let mut gate: Option<String> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--tier" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --tier requires a value");
                    return ExitCode::Usage;
                };
                if !matches!(*val, "0" | "1" | "2") {
                    let _ = writeln!(stderr, "ratchet check: invalid tier '{val}'");
                    return ExitCode::Usage;
                }
                tier_override = Some((*val).to_owned());
                i += 2;
            }
            "--gate" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --gate requires a value");
                    return ExitCode::Usage;
                };
                gate = Some((*val).to_owned());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet check: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let Some(cfg) = load_config_or_err(cwd, stderr) else {
        return ExitCode::Error;
    };
    let tiers = tier_override.map_or_else(
        || default_tiers.iter().map(|s| (*s).to_owned()).collect(),
        |t| vec![t],
    );
    let report = run_gates(&cfg, cwd, &CheckFilter { tiers, gate }, executor);
    let out_status = if json_mode {
        write_line(stdout, &report.to_json())
    } else {
        write_text(stdout, &report.format_text())
    };
    if out_status != ExitCode::Ok || !report.passed {
        ExitCode::Error
    } else {
        ExitCode::Ok
    }
}

fn run_bite_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut gate: Option<&str> = None;
    let mut list_only = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--gate" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --gate requires a value");
                    return ExitCode::Usage;
                };
                gate = Some(*val);
                i += 2;
            }
            "--list" => {
                list_only = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet bite: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let Some(cfg) = load_config_or_err(cwd, stderr) else {
        return ExitCode::Error;
    };
    match run_bites(&cfg, cwd, gate, list_only, executor) {
        Ok(report) => {
            let _ = write_text(stdout, &report.format_text());
            if report.passed {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet bite: {err}");
            ExitCode::Error
        }
    }
}

fn run_merge_ready_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut base = "main";
    let mut head = "HEAD";
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--base" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --base requires a value");
                    return ExitCode::Usage;
                };
                base = *val;
                i += 2;
            }
            "--head" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --head requires a value");
                    return ExitCode::Usage;
                };
                head = *val;
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet merge-ready: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let Some(cfg) = load_config_or_err(cwd, stderr) else {
        return ExitCode::Error;
    };
    let report = evaluate_merge_ready(&cfg, cwd, base, head, executor);
    if json_mode {
        let _ = write_line(stdout, &report.to_json());
    } else {
        let _ = write_text(stdout, &report.format_text());
    }
    if report.ready {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_watch_ci_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut branch: Option<&str> = None;
    let mut repo: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--branch" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet watch-ci: --branch requires a value");
                    return ExitCode::Usage;
                };
                branch = Some(*val);
                i += 2;
            }
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet watch-ci: --repo requires a value");
                    return ExitCode::Usage;
                };
                repo = Some(*val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet watch-ci: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let report = run_watch_ci(branch, repo, cwd, executor);
    if report.ok {
        write_line(stdout, &report.message)
    } else {
        let _ = writeln!(stderr, "{}", report.message);
        ExitCode::Error
    }
}

fn parse_json_flag_only(cmd: &str, args: &[&str], stderr: &mut dyn Write) -> Option<bool> {
    match args {
        [] => Some(false),
        ["--json"] => Some(true),
        other => {
            let _ = writeln!(
                stderr,
                "ratchet {cmd}: unexpected argument '{}'",
                other.join(" ")
            );
            None
        }
    }
}

fn run_audit_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(json_mode) = parse_json_flag_only("audit", args, stderr) else {
        return ExitCode::Usage;
    };
    let report = run_audit(cwd);
    if json_mode {
        let _ = write_line(stdout, &report.to_json());
    } else {
        let _ = write_text(stdout, &report.format_text());
    }
    if report.ok {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_doctor_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(json_mode) = parse_json_flag_only("doctor", args, stderr) else {
        return ExitCode::Usage;
    };
    let report = run_doctor(cwd, executor);
    if json_mode {
        let _ = write_line(stdout, &report.to_json());
    } else {
        let _ = write_text(stdout, &report.format_text());
    }
    if report.ok {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_status_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(json_mode) = parse_json_flag_only("status", args, stderr) else {
        return ExitCode::Usage;
    };
    match run_status(cwd) {
        Ok(report) => {
            if json_mode {
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet status: {err}");
            ExitCode::Error
        }
    }
}

fn run_dispute_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if args.is_empty() || args == ["--list"] {
        let items = list_disputes(cwd);
        if items.is_empty() {
            return write_line(stdout, "disputes: none");
        }
        for item in items {
            let _ = writeln!(stdout, "[{}] {} ({})", item.status, item.slug, item.path);
        }
        return ExitCode::Ok;
    }
    let mut slug: Option<&str> = None;
    let mut reason: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--new" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet dispute: --new requires a slug");
                    return ExitCode::Usage;
                };
                slug = Some(*val);
                i += 2;
            }
            "--reason" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet dispute: --reason requires text");
                    return ExitCode::Usage;
                };
                reason = Some(*val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet dispute: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let (Some(s), Some(r)) = (slug, reason) else {
        let _ = writeln!(stderr, "ratchet dispute: --new requires --reason");
        return ExitCode::Usage;
    };
    match create_dispute(cwd, s, r) {
        Ok(path) => write_line(stdout, &format!("created {}", path.display())),
        Err(err) => {
            let _ = writeln!(stderr, "ratchet dispute: {err}");
            ExitCode::Error
        }
    }
}

fn run_docs_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let write_file = match args {
        [] => false,
        ["--write"] => true,
        other => {
            let _ = writeln!(
                stderr,
                "ratchet docs: unexpected argument '{}'",
                other.join(" ")
            );
            return ExitCode::Usage;
        }
    };
    let Some(cfg) = load_config_or_err(cwd, stderr) else {
        return ExitCode::Error;
    };
    let rendered = cfg.render_binding_md();
    if write_file {
        let dest = cwd.join("docs/process/binding.md");
        if let Some(parent) = dest.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "ratchet docs: {err}");
            return ExitCode::Error;
        }
        if let Err(err) = fs::write(&dest, &rendered) {
            let _ = writeln!(stderr, "ratchet docs: {err}");
            return ExitCode::Error;
        }
        write_line(stdout, &format!("wrote {}", dest.display()))
    } else {
        write_text(stdout, &rendered)
    }
}

fn run_migrate_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut apply = false;
    let mut from_dir = cwd.to_path_buf();
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--apply" => {
                apply = true;
                i += 1;
            }
            "--from" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet migrate: --from requires a directory");
                    return ExitCode::Usage;
                };
                from_dir = PathBuf::from(val);
                i += 2;
            }
            "--output" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet migrate: --output requires a path");
                    return ExitCode::Usage;
                };
                output = Some(PathBuf::from(val));
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet migrate: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match migrate_directory(&from_dir, apply, output.as_deref()) {
        Ok(report) => {
            if let Some(path) = report.written_path {
                write_line(
                    stdout,
                    &format!(
                        "migrated {} (gates={}, guards={}, thresholds={}, bites={})",
                        path.display(),
                        report.gates_count,
                        report.guards_count,
                        report.thresholds_count,
                        report.bites_count
                    ),
                )
            } else {
                write_text(stdout, &report.toml)
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet migrate: {err}");
            ExitCode::Error
        }
    }
}

#[must_use]
pub fn run_in_dir(
    args: &[String],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match refs.as_slice() {
        [] | ["-h" | "--help" | "help"] => write_line(stdout, HELP_TEXT),
        ["-V" | "--version" | "version"] => {
            write_line(stdout, &format!("ratchet {VERSION} ({TARGET})"))
        }
        ["version", "--json"] => write_line(stdout, &version_json()),
        ["self-check"] => emit_self_check(ratchet_guards::self_check(), stdout, stderr),
        ["hook", rest @ ..] => run_hook_command(rest, cwd, stdin, stdout, stderr),
        ["check", rest @ ..] => run_check_command(rest, &["0", "1"], cwd, executor, stdout, stderr),
        ["check-push", rest @ ..] => {
            run_check_command(rest, &["0", "1"], cwd, executor, stdout, stderr)
        }
        ["check-deep", rest @ ..] => run_check_command(rest, &["2"], cwd, executor, stdout, stderr),
        ["bite", rest @ ..] => run_bite_command(rest, cwd, executor, stdout, stderr),
        ["merge-ready", rest @ ..] => run_merge_ready_command(rest, cwd, executor, stdout, stderr),
        ["watch-ci", rest @ ..] => run_watch_ci_command(rest, cwd, executor, stdout, stderr),
        ["next"] => write_text(stdout, &recommend_next(cwd).format_text()),
        ["audit", rest @ ..] => run_audit_command(rest, cwd, stdout, stderr),
        ["doctor", rest @ ..] => run_doctor_command(rest, cwd, executor, stdout, stderr),
        ["status", rest @ ..] => run_status_command(rest, cwd, stdout, stderr),
        ["dispute", rest @ ..] => run_dispute_command(rest, cwd, stdout, stderr),
        ["docs", rest @ ..] => run_docs_command(rest, cwd, stdout, stderr),
        ["migrate", rest @ ..] => run_migrate_command(rest, cwd, stdout, stderr),
        other => {
            let joined = other.join(" ");
            let _ = writeln!(stderr, "ratchet: unknown command '{joined}' (try --help)");
            ExitCode::Usage
        }
    }
}

#[must_use]
pub fn run_with_stdin(
    args: &[String],
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let cwd = std::env::current_dir().unwrap_or_default();
    let executor = SystemExecutor;
    run_in_dir(args, &cwd, &executor, stdin, stdout, stderr)
}

#[must_use]
pub fn run(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut empty = io::empty();
    run_with_stdin(args, &mut empty, stdout, stderr)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Cursor, Read, Write};
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use ratchet_core::runner::{CommandExecutor, CommandOutput, SystemExecutor};
    use ratchet_core::{ExitCode, TARGET, VERSION};

    use super::{emit_self_check, run, run_in_dir, run_with_stdin, version_json};

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    struct StubExec {
        code: i32,
        out: String,
    }

    impl CommandExecutor for StubExec {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.out.clone(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, _program: &str, _args: &[&str], _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.out.clone(),
                stderr: String::from("err"),
                duration_ms: 1,
            }
        }
    }

    fn temp_workspace(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-cli-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn invoke(args: &[&str]) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(&owned, &mut out, &mut err);
        let stdout = String::from_utf8(out).unwrap_or_default();
        let stderr = String::from_utf8(err).unwrap_or_default();
        (code, stdout, stderr)
    }

    fn invoke_dir(
        args: &[&str],
        dir: &Path,
        exec: &dyn CommandExecutor,
    ) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut empty = io::empty();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_in_dir(&owned, dir, exec, &mut empty, &mut out, &mut err);
        let stdout = String::from_utf8(out).unwrap_or_default();
        let stderr = String::from_utf8(err).unwrap_or_default();
        (code, stdout, stderr)
    }

    fn invoke_stdin(args: &[&str], input: &str) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut cursor = Cursor::new(input.as_bytes());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_stdin(&owned, &mut cursor, &mut out, &mut err);
        let stdout = String::from_utf8(out).unwrap_or_default();
        let stderr = String::from_utf8(err).unwrap_or_default();
        (code, stdout, stderr)
    }

    #[test]
    fn help_and_empty_args_print_usage() {
        for args in [&[][..], &["--help"][..], &["-h"][..], &["help"][..]] {
            let (code, out, err) = invoke(args);
            assert_eq!(code, ExitCode::Ok);
            assert!(out.contains("Usage: ratchet <command>"));
            assert_eq!(err, "");
        }
    }

    #[test]
    fn version_subcommands_and_flags() {
        let expected = format!("ratchet {VERSION} ({TARGET})\n");
        for args in [&["--version"][..], &["-V"][..], &["version"][..]] {
            let (code, out, err) = invoke(args);
            assert_eq!(code, ExitCode::Ok);
            assert_eq!(out, expected);
            assert_eq!(err, "");
        }

        let (code, out, err) = invoke(&["version", "--json"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, format!("{}\n", version_json()));
        assert!(out.contains("\"name\":\"ratchet\""));
        assert!(out.contains("\"protocol\":2"));
        assert_eq!(err, "");
    }

    #[test]
    fn self_check_reports_ok_and_handles_failure() {
        let (code, out, err) = invoke(&["self-check"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(
            out,
            format!("ratchet: self-check ok ({VERSION}, protocol v2)\n")
        );
        assert_eq!(err, "");

        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let failed = emit_self_check(false, &mut out_buf, &mut err_buf);
        assert_eq!(failed, ExitCode::Error);
        assert_eq!(out_buf, Vec::<u8>::new());
        assert_eq!(
            String::from_utf8(err_buf).unwrap_or_default(),
            "ratchet: self-check failed\n"
        );
    }

    #[test]
    fn hook_subcommand_parses_events_formats_and_errors() {
        let echo =
            "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"echo hi\"},\"cwd\":\"/tmp\"}";
        let (code, out, err) = invoke_stdin(&["hook", "pre-tool"], echo);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, "");
        assert_eq!(err, "");

        let (code, out, err) = invoke_stdin(&["hook", "pre-tool", "--format", "v2"], echo);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("\"decision\":\"allow\""));
        assert_eq!(err, "");

        let (code, out, err) = invoke_stdin(&["hook", "pre-tool", "--format=antigravity"], echo);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, "{\"decision\":\"ask\"}\n");
        assert_eq!(err, "");

        for bad in [
            &["hook"][..],
            &["hook", "bad-event"][..],
            &["hook", "pre-tool", "--format"][..],
            &["hook", "pre-tool", "--format", "bad"][..],
            &["hook", "pre-tool", "--format=bad"][..],
            &["hook", "pre-tool", "--extra"][..],
        ] {
            let (c, _, e) = invoke_stdin(bad, echo);
            assert_eq!(c, ExitCode::Usage);
            assert_ne!(e, "");
        }

        let owned = vec![String::from("hook"), String::from("pre-tool")];
        let mut reader = FailingReader;
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let read_err = run_with_stdin(&owned, &mut reader, &mut out_buf, &mut err_buf);
        assert_eq!(read_err, ExitCode::Error);
    }

    #[test]
    fn migrate_check_docs_audit_doctor_status_dispute_and_other_commands() {
        let dir = temp_workspace("e2e");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("guards"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| lint | l | 0 | | `just lint` |\n| test | t | 1 | | `just test` |\n| deep | d | 2 | | `just deep` |\n",
        );
        let _ = fs::write(
            dir.join("justfile"),
            "lint:\n    echo lint-ok\ntest:\n    echo test-ok\ndeep:\n    echo deep-ok\n",
        );
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "[[group]]\nname = \"harness\"\nedit = \"deny\"\npaths = [\".claude/**\"]\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"fail\"\nwrite = { path = \"x.txt\", content = \"bad\" }\n",
        );

        let sys = SystemExecutor;
        let (c, out, _) = invoke_dir(&["migrate", "--from", &dir.to_string_lossy()], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("[project]"));

        let out_path = dir.join("ratchet.toml");
        let (c, out, _) = invoke_dir(
            &[
                "migrate",
                "--apply",
                "--from",
                &dir.to_string_lossy(),
                "--output",
                &out_path.to_string_lossy(),
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("migrated"));

        let (c, out, _) = invoke_dir(&["check"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet check: ok"));

        let (c, out, _) = invoke_dir(&["check", "--tier", "0", "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"passed\":true"));

        let (c, _, _) = invoke_dir(&["check", "--gate", "lint"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);

        let (c, _, _) = invoke_dir(&["check-push"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);

        let (c, out, _) = invoke_dir(&["check-deep"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("deep"));

        let fail_exec = StubExec {
            code: 1,
            out: String::from("fail"),
        };
        let (c, _, _) = invoke_dir(&["check"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["bite", "--list"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("lint :: b1"));

        let (c, _, _) = invoke_dir(&["bite", "--gate", "lint"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Ok);

        let pass_exec = StubExec {
            code: 0,
            out: String::from("ok"),
        };
        let (c, _, _) = invoke_dir(&["bite"], &dir, &pass_exec);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(
            &["merge-ready", "--base", "main", "--head", "HEAD"],
            &dir,
            &pass_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("agent-merge-ready"));

        let guard_exec = StubExec {
            code: 0,
            out: String::from(".claude/settings.json\n"),
        };
        let (c, out, _) = invoke_dir(&["merge-ready", "--json"], &dir, &guard_exec);
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("\"ready\":false"));

        let (c, out, _) = invoke_dir(
            &["watch-ci", "--branch", "main", "--repo", "o/r"],
            &dir,
            &pass_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("watch-ci:"));

        let (c, _, _) = invoke_dir(&["watch-ci"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["next"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("next:"));

        let (c, out, _) = invoke_dir(&["audit"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet audit: ok"));

        let (c, out, _) = invoke_dir(&["audit", "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"ok\":true"));

        let (c, out, _) = invoke_dir(&["doctor"], &dir, &pass_exec);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("[OK]"));

        let (c, out, _) = invoke_dir(&["doctor", "--json"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("\"ok\":false"));

        let (c, out, _) = invoke_dir(&["status"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("tier0=1"));

        let (c, out, _) = invoke_dir(&["status", "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"schema_version\":1"));

        let (c, out, _) = invoke_dir(&["dispute", "--list"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("disputes: none"));

        let (c, out, _) = invoke_dir(
            &["dispute", "--new", "lint-rule", "--reason", "too noisy"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("created"));

        let (c, out, _) = invoke_dir(&["dispute"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("0001-lint-rule"));

        let (c, out, _) = invoke_dir(&["docs"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("# Binding"));

        let (c, out, _) = invoke_dir(&["docs", "--write"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("wrote"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn subcommand_usage_and_error_paths() {
        let dir = temp_workspace("errs");
        let sys = SystemExecutor;
        for bad in [
            &["check", "--tier"][..],
            &["check", "--tier", "9"][..],
            &["check", "--gate"][..],
            &["check", "--bad"][..],
            &["bite", "--gate"][..],
            &["bite", "--bad"][..],
            &["merge-ready", "--base"][..],
            &["merge-ready", "--head"][..],
            &["merge-ready", "--bad"][..],
            &["watch-ci", "--branch"][..],
            &["watch-ci", "--repo"][..],
            &["watch-ci", "--bad"][..],
            &["audit", "--bad"][..],
            &["doctor", "--bad"][..],
            &["status", "--bad"][..],
            &["dispute", "--new"][..],
            &["dispute", "--reason"][..],
            &["dispute", "--new", "only"][..],
            &["dispute", "--bad"][..],
            &["docs", "--bad"][..],
            &["migrate", "--from"][..],
            &["migrate", "--output"][..],
            &["migrate", "--bad"][..],
        ] {
            let (c, _, e) = invoke_dir(bad, &dir, &sys);
            assert_eq!(c, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(e, "");
        }

        for missing in [
            &["check"][..],
            &["bite"][..],
            &["merge-ready"][..],
            &["audit"][..],
            &["status"][..],
            &["docs"][..],
            &["migrate"][..],
            &["dispute", "--new", "---", "--reason", "x"][..],
        ] {
            let (c, _, _) = invoke_dir(missing, &dir, &sys);
            assert_eq!(c, ExitCode::Error, "expected Error for {missing:?}");
        }

        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"x\"\nschema_version = 1\n",
        );
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("quality/bites.toml"), "[[bite]]\nname = \"bad\"\n");
        let (c, _, _) = invoke_dir(&["bite"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);

        let _ = fs::write(dir.join("docs"), "blocker");
        let (c, _, _) = invoke_dir(&["docs", "--write"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);
        let _ = fs::remove_file(dir.join("docs"));
        let _ = fs::create_dir_all(dir.join("docs/process/binding.md"));
        let (c, _, _) = invoke_dir(&["docs", "--write"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_command_exits_with_usage() {
        let (code, out, err) = invoke(&["nope", "--flag"]);
        assert_eq!(code, ExitCode::Usage);
        assert_eq!(out, "");
        assert_eq!(err, "ratchet: unknown command 'nope --flag' (try --help)\n");
    }

    #[test]
    fn write_failure_returns_error_exit_code() {
        let mut stdout = FailingWriter;
        let mut stderr = Vec::new();
        let code = run(&[String::from("--version")], &mut stdout, &mut stderr);
        assert_eq!(code, ExitCode::Error);
        assert!(stdout.flush().is_ok());

        let mut stdout2 = FailingWriter;
        let mut stderr2 = Vec::new();
        let mut empty = io::empty();
        let code2 = run_in_dir(
            &[String::from("next")],
            Path::new("/tmp"),
            &SystemExecutor,
            &mut empty,
            &mut stdout2,
            &mut stderr2,
        );
        assert_eq!(code2, ExitCode::Error);
    }
}
