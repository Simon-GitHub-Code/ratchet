use crate::json::JsonValue;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub(super) struct ProcessOutcome {
    pub(super) exit_code: Option<i32>,
    pub(super) timed_out: bool,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

pub(super) fn run_process_with_timeout(
    argv: &[String],
    cwd: &Path,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    extra_env: &[(&str, &str)],
) -> Result<ProcessOutcome, String> {
    let (prog, cmd_args) = argv.split_first().ok_or("empty command")?;
    let mut cmd = Command::new(prog);
    cmd.args(cmd_args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot execute {prog}: {e}"))?;
    if let Some(payload) = stdin_bytes
        && let Some(mut handle) = child.stdin.take()
    {
        let _ = handle.write_all(payload);
    }
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let t_out = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.map(|mut p| p.read_to_end(&mut buf));
        buf
    });
    let t_err = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.map(|mut p| p.read_to_end(&mut buf));
        buf
    });
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break Some(st);
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(5));
    };
    Ok(ProcessOutcome {
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        stdout: t_out.join().unwrap_or_default(),
        stderr: t_err.join().unwrap_or_default(),
    })
}

pub(super) fn round_one_decimal(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub(super) fn round_four_decimals(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub(super) fn format_rate(v: f64) -> String {
    format!("{:.1}", round_one_decimal(v))
}

pub(super) fn json_f64(v: f64) -> JsonValue {
    JsonValue::Float(format!("{v}"))
}

pub(super) fn json_strings(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::Str(s.clone())).collect())
}
