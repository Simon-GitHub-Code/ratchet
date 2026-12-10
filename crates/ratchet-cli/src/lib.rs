use std::io::{self, Read, Write};

use ratchet_core::{ExitCode, JsonValue, TARGET, VERSION};
use ratchet_guards::{HookEvent, PROTOCOL_VERSION, RuntimeFormat, run_hook};

const HELP_TEXT: &str = "\
Usage: ratchet <command>

Commands:
  hook <event> [--format <fmt>]  Run guard hook reading JSON from stdin
  version [--json]               Print CLI version and target
  self-check                     Verify built-in guard protocol
  help                           Show this help message

Events:
  pre-tool, post-tool, stop, session-start, subagent-start

Formats:
  auto, claude, antigravity, codex, grok, pi, opencode, v2

Options:
  -V, --version                  Print CLI version and target
  -h, --help                     Show this help message";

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

fn run_hook_command(
    args: &[&str],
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
    let fallback_cwd = std::env::current_dir().unwrap_or_default();
    let rendered = run_hook(event, &input, format, &fallback_cwd);
    if rendered.is_empty() {
        ExitCode::Ok
    } else {
        write_line(stdout, &rendered)
    }
}

#[must_use]
pub fn run_with_stdin(
    args: &[String],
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
        ["hook", rest @ ..] => run_hook_command(rest, stdin, stdout, stderr),
        other => {
            let joined = other.join(" ");
            let _ = writeln!(stderr, "ratchet: unknown command '{joined}' (try --help)");
            ExitCode::Usage
        }
    }
}

#[must_use]
pub fn run(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut empty = io::empty();
    run_with_stdin(args, &mut empty, stdout, stderr)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor, Read, Write};

    use ratchet_core::{ExitCode, TARGET, VERSION};

    use super::{emit_self_check, run, run_with_stdin, version_json};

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

    fn invoke(args: &[&str]) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(&owned, &mut out, &mut err);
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
    }
}
