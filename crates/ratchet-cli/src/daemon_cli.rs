use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use ratchet_core::daemon::{
    DAEMON_AUTO_ENV, DEFAULT_DEBOUNCE_MS, DEFAULT_POLL_MS, DaemonCheckReport, DaemonCheckRequest,
    DaemonConfig, DaemonError, check_via_daemon, default_socket_path, pid_path_for_socket, ping,
    query_status, query_workspace, run_daemon_foreground, send_invalidate, send_shutdown,
};
use ratchet_core::tui::{TuiOptions, run_tui_loop};
use ratchet_core::workspace::{WorkspaceGraph, list_workspace_files};
use ratchet_core::{CONFIG_FILENAME, ExitCode, JsonValue, RatchetConfig, TARGET, VERSION};

const DAEMON_HELP: &str = "\
Usage: ratchetd [options]

Options:
  --repo <dir>       Repository root directory (default: current directory)
  --socket <path>    Unix domain socket path (default: <repo>/.ratchet/ratchetd.sock)
  --poll-ms <ms>     Background watcher poll interval in milliseconds (default: 500)
  --no-watch         Disable background file watcher
  -V, --version      Print ratchetd version and target
  -h, --help         Show this help message";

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

#[must_use]
pub fn parse_bool_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[must_use]
pub fn daemon_auto_enabled() -> bool {
    parse_bool_flag(std::env::var(DAEMON_AUTO_ENV).ok().as_deref())
}

fn resolve_ratchetd_near(exe: &Path) -> Option<PathBuf> {
    exe.parent()
        .map(|dir| dir.join("ratchetd"))
        .filter(|path| path.is_file())
}

#[must_use]
pub fn build_spawn_command(
    exe: &Path,
    repo: &Path,
    socket: &Path,
    poll_ms: u64,
    watch: bool,
) -> Command {
    let mut cmd = if let Some(bin) = resolve_ratchetd_near(exe) {
        Command::new(bin)
    } else {
        let mut c = Command::new(exe);
        c.args(["daemon", "start", "--foreground"]);
        c
    };
    cmd.arg("--repo")
        .arg(repo)
        .arg("--socket")
        .arg(socket)
        .arg("--poll-ms")
        .arg(poll_ms.to_string());
    if !watch {
        cmd.arg("--no-watch");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

fn wait_for_daemon_ready(
    socket: &Path,
    child: &mut std::process::Child,
) -> Result<(), DaemonError> {
    for _ in 0..80 {
        if ping(socket).is_ok() {
            return Ok(());
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err(DaemonError::Io(format!(
        "ratchetd failed to bind socket at {}",
        socket.display()
    )))
}

fn spawn_detached_daemon(
    repo: &Path,
    socket: &Path,
    poll_ms: u64,
    watch: bool,
) -> Result<(), DaemonError> {
    let exe = std::env::current_exe()?;
    let mut cmd = build_spawn_command(&exe, repo, socket, poll_ms, watch);
    let mut child = cmd.spawn()?;
    wait_for_daemon_ready(socket, &mut child)
}

#[must_use]
pub fn collect_dirty_changed_paths(root: &Path) -> Vec<String> {
    if !root.join(".git").exists() {
        return Vec::new();
    }
    let Some(out) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain=v1", "-uall"])
        .output()
        .ok()
        .filter(|o| o.status.success())
    else {
        return Vec::new();
    };
    let mut paths: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.len() >= 4)
        .map(|line| {
            let rest = &line[3..];
            let path = rest.split_once(" -> ").map_or(rest, |(_, new)| new).trim();
            path.trim_matches('"').trim_start_matches("./").to_owned()
        })
        .filter(|norm| !norm.is_empty())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

#[derive(Clone, Copy)]
struct DaemonPrintOpts {
    json: bool,
    verbose: bool,
}

#[must_use]
pub fn try_check_via_daemon(
    cwd: &Path,
    req: &DaemonCheckRequest,
    json_mode: bool,
    verbose: bool,
    socket_override: Option<&Path>,
    auto_start: bool,
    stdout: &mut dyn Write,
) -> Option<(ExitCode, DaemonCheckReport)> {
    try_check_via_daemon_with(
        cwd,
        req,
        DaemonPrintOpts {
            json: json_mode,
            verbose,
        },
        socket_override,
        auto_start,
        stdout,
        &spawn_detached_daemon,
    )
}

type DaemonSpawner<'a> = &'a dyn Fn(&Path, &Path, u64, bool) -> Result<(), DaemonError>;

fn try_check_via_daemon_with(
    cwd: &Path,
    req: &DaemonCheckRequest,
    opts: DaemonPrintOpts,
    socket_override: Option<&Path>,
    auto_start: bool,
    stdout: &mut dyn Write,
    spawner: DaemonSpawner<'_>,
) -> Option<(ExitCode, DaemonCheckReport)> {
    let sock = socket_override.map_or_else(|| default_socket_path(cwd), Path::to_path_buf);
    let mut on_chunk = |gate_name: &str, kind: &str, line: &str| {
        let _ = writeln!(stdout, "[{gate_name}:{kind}] {line}");
        let _ = stdout.flush();
    };
    let report = if let Ok(rep) = check_via_daemon(&sock, req, &mut on_chunk) {
        rep
    } else {
        if !auto_start || ping(&sock).is_ok() {
            return None;
        }
        if spawner(cwd, &sock, DEFAULT_POLL_MS, true).is_err() {
            return None;
        }
        check_via_daemon(&sock, req, &mut on_chunk).ok()?
    };
    let out_status = if opts.json {
        write_line(stdout, &report.to_json())
    } else {
        write_text(stdout, &report.format_text_with_verbose(opts.verbose))
    };
    let code = if out_status != ExitCode::Ok {
        ExitCode::Error
    } else if !report.contradictions.is_empty() {
        ExitCode::Usage
    } else if !report.passed {
        ExitCode::Error
    } else {
        ExitCode::Ok
    };
    Some((code, report))
}

fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn run_daemon_start(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    run_daemon_start_with(args, cwd, stdout, stderr, &spawn_detached_daemon)
}

fn run_daemon_start_with(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    spawner: DaemonSpawner<'_>,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut socket: Option<PathBuf> = None;
    let mut poll_ms = DEFAULT_POLL_MS;
    let mut foreground = false;
    let mut watch = true;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon start: --repo requires a directory");
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon start: --socket requires a path");
                    return ExitCode::Usage;
                };
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            "--poll-ms" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon start: --poll-ms requires a number");
                    return ExitCode::Usage;
                };
                let Ok(parsed) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet daemon start: invalid --poll-ms '{val}'");
                    return ExitCode::Usage;
                };
                poll_ms = parsed;
                i += 2;
            }
            "--foreground" => {
                foreground = true;
                i += 1;
            }
            "--no-watch" => {
                watch = false;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet daemon start: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let socket_path = socket.unwrap_or_else(|| default_socket_path(&repo));
    if foreground {
        let cfg = DaemonConfig {
            repo_root: repo,
            socket_path,
            poll_ms,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch,
        };
        match run_daemon_foreground(&cfg) {
            Ok(()) => ExitCode::Ok,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet daemon start: {err}");
                ExitCode::Error
            }
        }
    } else {
        if ping(&socket_path).is_ok() {
            return write_line(
                stdout,
                &format!("ratchetd: already running at {}", socket_path.display()),
            );
        }
        match spawner(&repo, &socket_path, poll_ms, watch) {
            Ok(()) => write_line(
                stdout,
                &format!("ratchetd: started at {}", socket_path.display()),
            ),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet daemon start: {err}");
                ExitCode::Error
            }
        }
    }
}

fn run_daemon_stop(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut socket: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon stop: --socket requires a path");
                    return ExitCode::Usage;
                };
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet daemon stop: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let sock = socket.unwrap_or_else(|| default_socket_path(cwd));
    if send_shutdown(&sock).is_ok() {
        let _ = (0..40).find(|_| {
            thread::sleep(Duration::from_millis(5));
            !sock.exists()
        });
        write_line(stdout, &format!("ratchetd: stopped ({})", sock.display()))
    } else {
        if sock.exists() {
            let _ = fs::remove_file(&sock);
        }
        let pid = pid_path_for_socket(&sock);
        if pid.exists() {
            let _ = fs::remove_file(&pid);
        }
        write_line(stdout, "ratchetd: not running")
    }
}

fn run_daemon_status(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut socket: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon status: --socket requires a path");
                    return ExitCode::Usage;
                };
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet daemon status: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let sock = socket.unwrap_or_else(|| default_socket_path(cwd));
    if let Ok(st) = query_status(&sock) {
        if json_mode {
            write_line(stdout, &st.to_json())
        } else {
            write_text(stdout, &st.format_text())
        }
    } else if json_mode {
        let stopped = JsonValue::Object(vec![
            (String::from("running"), JsonValue::Bool(false)),
            (
                String::from("socket"),
                JsonValue::Str(sock.display().to_string()),
            ),
        ])
        .to_json();
        write_line(stdout, &stopped)
    } else {
        write_line(stdout, "ratchetd: stopped")
    }
}

fn run_daemon_workspace(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut socket: Option<PathBuf> = None;
    let mut changed: Vec<String> = Vec::new();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet daemon workspace: --repo requires a directory"
                    );
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon workspace: --socket requires a path");
                    return ExitCode::Usage;
                };
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            "--changed" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon workspace: --changed requires paths");
                    return ExitCode::Usage;
                };
                changed = parse_csv_list(val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet daemon workspace: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let sock = socket.unwrap_or_else(|| default_socket_path(&repo));
    if json_mode && let Ok(resp) = query_workspace(&sock, &changed) {
        return write_line(stdout, &resp.to_json());
    }
    let files = list_workspace_files(&repo);
    let graph = WorkspaceGraph::discover_from_files(&repo, &files);
    let affected_pkgs = graph.affected_packages(&changed);
    let affected_gates = RatchetConfig::load(&repo.join(CONFIG_FILENAME))
        .map(|cfg| graph.affected_gates(&cfg, &changed))
        .unwrap_or_default();
    if json_mode {
        let payload = JsonValue::Object(vec![
            (String::from("graph"), graph.to_json_value()),
            (
                String::from("affected_packages"),
                JsonValue::Array(affected_pkgs.into_iter().map(JsonValue::Str).collect()),
            ),
            (
                String::from("affected_gates"),
                JsonValue::Array(affected_gates.into_iter().map(JsonValue::Str).collect()),
            ),
        ])
        .to_json();
        return write_line(stdout, &payload);
    }
    if graph.packages.is_empty() {
        return write_line(stdout, "workspace: no packages discovered");
    }
    for pkg in &graph.packages {
        let deps = if pkg.dependencies.is_empty() {
            String::from("-")
        } else {
            pkg.dependencies.join(",")
        };
        let _ = writeln!(
            stdout,
            "[{}] {} ({}) deps={deps}",
            pkg.ecosystem.as_str(),
            pkg.name,
            pkg.root
        );
    }
    if !changed.is_empty() {
        let _ = writeln!(stdout, "affected_packages: {}", affected_pkgs.join(","));
        let _ = writeln!(stdout, "affected_gates: {}", affected_gates.join(","));
    }
    ExitCode::Ok
}

fn run_daemon_invalidate(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut socket: Option<PathBuf> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut all = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet daemon invalidate: --socket requires a path"
                    );
                    return ExitCode::Usage;
                };
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            "--paths" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet daemon invalidate: --paths requires values");
                    return ExitCode::Usage;
                };
                paths = parse_csv_list(val);
                i += 2;
            }
            "--all" => {
                all = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet daemon invalidate: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let sock = socket.unwrap_or_else(|| default_socket_path(cwd));
    match send_invalidate(&sock, &paths, all) {
        Ok(gates) => write_line(stdout, &format!("invalidated: {}", gates.join(","))),
        Err(err) => {
            let _ = writeln!(stderr, "ratchet daemon invalidate: {err}");
            ExitCode::Error
        }
    }
}

#[must_use]
pub fn render_systemd_user_unit(exe: &Path) -> String {
    let exec_start = resolve_ratchetd_near(exe).map_or_else(
        || format!("\"{}\" daemon start --foreground", exe.display()),
        |bin| format!("\"{}\"", bin.display()),
    );
    format!(
        "[Unit]\n\
         Description=Ratchet background gate daemon for %f\n\
         After=default.target\n\n\
         [Service]\n\
         Type=simple\n\
         WorkingDirectory=%f\n\
         ExecStart={exec_start} --repo %f\n\
         Restart=on-failure\n\
         RestartSec=2\n\n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

fn resolve_systemd_user_dir(xdg: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(val) = xdg.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(val).join("systemd/user"));
    }
    home.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".config/systemd/user"))
}

fn default_systemd_user_dir() -> Option<PathBuf> {
    resolve_systemd_user_dir(
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

#[derive(Default)]
struct InstallServiceArgs {
    unit_dir: Option<PathBuf>,
    bin_override: Option<PathBuf>,
    repo: Option<PathBuf>,
    print_only: bool,
    no_systemctl: bool,
}

fn parse_install_service_args(args: &[&str]) -> Result<InstallServiceArgs, String> {
    let mut parsed = InstallServiceArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--unit-dir" => {
                let Some(val) = args.get(i + 1) else {
                    return Err(String::from("--unit-dir requires a directory"));
                };
                parsed.unit_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--bin" => {
                let Some(val) = args.get(i + 1) else {
                    return Err(String::from("--bin requires a path"));
                };
                parsed.bin_override = Some(PathBuf::from(val));
                i += 2;
            }
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    return Err(String::from("--repo requires a directory"));
                };
                parsed.repo = Some(PathBuf::from(val));
                i += 2;
            }
            "--print-only" | "--dry-run" => {
                parsed.print_only = true;
                i += 1;
            }
            "--no-systemctl" => {
                parsed.no_systemctl = true;
                i += 1;
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
    }
    Ok(parsed)
}

fn resolve_install_exe(bin_override: Option<PathBuf>, current_exe: Option<PathBuf>) -> PathBuf {
    bin_override
        .or(current_exe)
        .unwrap_or_else(|| PathBuf::from("ratchet"))
}

fn install_systemd_service_with(
    parsed: InstallServiceArgs,
    default_dir: Option<PathBuf>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let exe = resolve_install_exe(parsed.bin_override, std::env::current_exe().ok());
    let unit_body = render_systemd_user_unit(&exe);
    if parsed.print_only {
        return write_text(stdout, &unit_body);
    }
    let Some(target_dir) = parsed.unit_dir.or(default_dir) else {
        let _ = writeln!(
            stderr,
            "ratchet daemon install-service: cannot determine ~/.config/systemd/user"
        );
        return ExitCode::Error;
    };
    if let Err(err) = fs::create_dir_all(&target_dir) {
        let _ = writeln!(stderr, "ratchet daemon install-service: {err}");
        return ExitCode::Error;
    }
    let unit_path = target_dir.join("ratchetd@.service");
    if let Err(err) = fs::write(&unit_path, &unit_body) {
        let _ = writeln!(stderr, "ratchet daemon install-service: {err}");
        return ExitCode::Error;
    }
    if !parsed.no_systemctl {
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = writeln!(stdout, "installed {}", unit_path.display());
    if let Some(repo_dir) = parsed.repo {
        let abs_repo = fs::canonicalize(&repo_dir).unwrap_or(repo_dir);
        let _ = writeln!(
            stdout,
            "enable with: systemctl --user enable --now \"ratchetd@$(systemd-escape --path '{}').service\"",
            abs_repo.display()
        );
    }
    ExitCode::Ok
}

fn run_daemon_install_service(
    args: &[&str],
    _cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let parsed = match parse_install_service_args(args) {
        Ok(p) => p,
        Err(msg) => {
            let _ = writeln!(stderr, "ratchet daemon install-service: {msg}");
            return ExitCode::Usage;
        }
    };
    install_systemd_service_with(parsed, default_systemd_user_dir(), stdout, stderr)
}

#[must_use]
pub fn run_daemon_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        ["start", rest @ ..] => run_daemon_start(rest, cwd, stdout, stderr),
        ["stop", rest @ ..] => run_daemon_stop(rest, cwd, stdout, stderr),
        ["status", rest @ ..] => run_daemon_status(rest, cwd, stdout, stderr),
        ["workspace", rest @ ..] => run_daemon_workspace(rest, cwd, stdout, stderr),
        ["invalidate", rest @ ..] => run_daemon_invalidate(rest, cwd, stdout, stderr),
        ["install-service", rest @ ..] => run_daemon_install_service(rest, cwd, stdout, stderr),
        ["pool-check", rest @ ..] => run_daemon_pool_check(rest, stdout, stderr),
        [] => {
            let _ = writeln!(
                stderr,
                "ratchet daemon: missing subcommand (start|stop|status|workspace|invalidate|install-service|pool-check)"
            );
            ExitCode::Usage
        }
        [other, ..] => {
            let _ = writeln!(stderr, "ratchet daemon: unknown subcommand '{other}'");
            ExitCode::Usage
        }
    }
}

fn run_daemon_pool_check(
    args: &[&str],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut program = String::new();
    let mut cmd_args = Vec::new();
    let mut max_warm = 1_usize;
    let mut json_mode = false;
    let mut i = 0_usize;
    while i < args.len() {
        match args[i] {
            "--program" if i + 1 < args.len() => {
                args[i + 1].clone_into(&mut program);
                i += 2;
            }
            "--arg" if i + 1 < args.len() => {
                cmd_args.push(args[i + 1].to_owned());
                i += 2;
            }
            "--max-warm" if i + 1 < args.len() => match args[i + 1].parse::<usize>() {
                Ok(n) if n > 0 => {
                    max_warm = n;
                    i += 2;
                }
                _ => {
                    let _ = writeln!(
                        stderr,
                        "ratchet daemon pool-check: --max-warm must be positive"
                    );
                    return ExitCode::Usage;
                }
            },
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet daemon pool-check: unexpected '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if program.is_empty() {
        let _ = writeln!(stderr, "ratchet daemon pool-check: --program is required");
        return ExitCode::Usage;
    }
    let pool =
        ratchet_core::daemon::WarmServicePool::new(ratchet_core::daemon::ServicePoolConfig {
            program,
            args: cmd_args,
            max_warm,
        });
    let res = pool
        .acquire()
        .map(drop)
        .and_then(|()| pool.acquire().map(drop));
    let stats = pool.stats();
    pool.shutdown();
    match res {
        Ok(()) => {
            let ok = stats.reused >= 1;
            let body = if json_mode {
                ratchet_core::JsonValue::Object(vec![
                    (String::from("ok"), ratchet_core::JsonValue::Bool(ok)),
                    (
                        String::from("spawned"),
                        ratchet_core::JsonValue::U64(stats.spawned),
                    ),
                    (
                        String::from("reused"),
                        ratchet_core::JsonValue::U64(stats.reused),
                    ),
                ])
                .to_json()
            } else {
                format!(
                    "pool-check: {} (spawned={}, reused={})",
                    if ok { "ok" } else { "fail" },
                    stats.spawned,
                    stats.reused
                )
            };
            let _ = writeln!(stdout, "{body}");
            if ok { ExitCode::Ok } else { ExitCode::Error }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet daemon pool-check: {err}");
            ExitCode::Error
        }
    }
}

#[must_use]
pub fn run_tui_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut socket: Option<PathBuf> = None;
    let mut opts = TuiOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--once" => {
                opts.once = true;
                i += 1;
            }
            "--json" => {
                opts.json = true;
                i += 1;
            }
            "--no-ansi" => {
                opts.ansi = false;
                i += 1;
            }
            "--interval-ms" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet tui: --interval-ms requires a number");
                    return ExitCode::Usage;
                };
                let Ok(parsed) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet tui: invalid --interval-ms '{val}'");
                    return ExitCode::Usage;
                };
                opts.interval_ms = parsed;
                i += 2;
            }
            "--max-frames" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet tui: --max-frames requires a number");
                    return ExitCode::Usage;
                };
                let Ok(parsed) = val.parse::<usize>() else {
                    let _ = writeln!(stderr, "ratchet tui: invalid --max-frames '{val}'");
                    return ExitCode::Usage;
                };
                opts.max_frames = parsed;
                i += 2;
            }
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet tui: --socket requires a path");
                    return ExitCode::Usage;
                };
                socket = Some(PathBuf::from(val));
                i += 2;
            }
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet tui: --repo requires a directory");
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet tui: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if run_tui_loop(&repo, socket.as_deref(), &opts, stdout) {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

#[must_use]
pub fn run_daemon_main(
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["-h" | "--help" | "help"] => write_line(stdout, DAEMON_HELP),
        ["-V" | "--version" | "version"] => {
            write_line(stdout, &format!("ratchetd {VERSION} ({TARGET})"))
        }
        other => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let mut forwarded = Vec::with_capacity(other.len() + 1);
            forwarded.push("--foreground");
            forwarded.extend_from_slice(other);
            run_daemon_start(&forwarded, &cwd, stdout, stderr)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    use ratchet_core::ExitCode;
    use ratchet_core::daemon::{
        DEFAULT_DEBOUNCE_MS, DaemonConfig, DaemonError, start_daemon_background,
    };

    use super::{
        DaemonCheckRequest, DaemonPrintOpts, build_spawn_command, run_daemon_start_with,
        try_check_via_daemon_with, wait_for_daemon_ready,
    };

    #[test]
    fn daemon_spawner_and_wait_helpers_cover_success_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-dcli-unit-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"u\"\nschema_version = 1\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"echo ok\"\n",
        );

        let sock = dir.join(".ratchet/ratchetd.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;
        let mut sleeper = Command::new("sleep")
            .arg("1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        assert!(wait_for_daemon_ready(&sock, &mut sleeper).is_ok());
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        handle.stop();

        let mut out = Vec::new();
        let mut err = Vec::new();
        let handles = std::cell::RefCell::new(Vec::new());
        let ok_spawner =
            |repo: &Path, sock_p: &Path, _poll: u64, _watch: bool| -> Result<(), DaemonError> {
                let h = start_daemon_background(DaemonConfig {
                    repo_root: repo.to_path_buf(),
                    socket_path: sock_p.to_path_buf(),
                    poll_ms: 0,
                    debounce_ms: DEFAULT_DEBOUNCE_MS,
                    watch: false,
                })?;
                handles.borrow_mut().push(h);
                Ok(())
            };
        assert_eq!(
            run_daemon_start_with(&[], &dir, &mut out, &mut err, &ok_spawner),
            ExitCode::Ok
        );
        assert!(
            String::from_utf8(out)
                .unwrap_or_default()
                .contains("started at")
        );
        for h in handles.borrow_mut().drain(..) {
            h.stop();
        }

        let mut chk_out = Vec::new();
        let auto_code = try_check_via_daemon_with(
            &dir,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                stream: false,
                ..DaemonCheckRequest::default()
            },
            DaemonPrintOpts {
                json: true,
                verbose: false,
            },
            Some(&sock),
            true,
            &mut chk_out,
            &ok_spawner,
        );
        assert_eq!(auto_code.map(|(c, _)| c), Some(ExitCode::Ok));
        for h in handles.borrow_mut().drain(..) {
            h.stop();
        }

        let flag_dir = std::env::temp_dir().join(format!(
            "ratchet-dcli-shadow-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&flag_dir)?;
        let ext_flag = flag_dir.join("fail.flag");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            format!(
                "[project]\nname = \"u\"\nschema_version = 1\n[[gate]]\nname = \"sg\"\ntier = \"0\"\ncommand = \"if [ -f '{}' ]; then exit 1; else echo ok; fi\"\n",
                ext_flag.display()
            ),
        );
        let shadow_handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;
        chk_out.clear();
        let warm = try_check_via_daemon_with(
            &dir,
            &DaemonCheckRequest {
                gate: Some(String::from("sg")),
                stream: false,
                ..DaemonCheckRequest::default()
            },
            DaemonPrintOpts {
                json: true,
                verbose: false,
            },
            Some(&sock),
            false,
            &mut chk_out,
            &ok_spawner,
        );
        assert_eq!(warm.map(|(c, _)| c), Some(ExitCode::Ok));
        fs::write(&ext_flag, "boom\n")?;
        chk_out.clear();
        let contradict = try_check_via_daemon_with(
            &dir,
            &DaemonCheckRequest {
                gate: Some(String::from("sg")),
                stream: false,
                verdict_shadow: true,
                ..DaemonCheckRequest::default()
            },
            DaemonPrintOpts {
                json: true,
                verbose: false,
            },
            Some(&sock),
            false,
            &mut chk_out,
            &ok_spawner,
        );
        assert_eq!(contradict.map(|(c, _)| c), Some(ExitCode::Usage));
        assert!(String::from_utf8_lossy(&chk_out).contains("CONTRADICTION:"));
        chk_out.clear();
        let plain_fail = try_check_via_daemon_with(
            &dir,
            &DaemonCheckRequest {
                gate: Some(String::from("sg")),
                stream: false,
                ..DaemonCheckRequest::default()
            },
            DaemonPrintOpts {
                json: true,
                verbose: false,
            },
            Some(&sock),
            false,
            &mut chk_out,
            &ok_spawner,
        );
        assert_eq!(plain_fail.map(|(c, _)| c), Some(ExitCode::Error));
        shadow_handle.stop();
        let _ = fs::remove_dir_all(&flag_dir);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn build_spawn_command_detaches_pgid_and_auto_start_falls_back_on_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-dcli-pgid-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let sock = dir.join(".ratchet/ratchetd.sock");

        let failing_spawner =
            |_repo: &Path, _sock_p: &Path, _poll: u64, _watch: bool| -> Result<(), DaemonError> {
                Err(DaemonError::Io(String::from("spawn failed")))
            };
        let mut fallback_out = Vec::new();
        let fallback_code = try_check_via_daemon_with(
            &dir,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                gates: vec![String::from("g")],
                fail_fast: true,
                stream: false,
                ..DaemonCheckRequest::default()
            },
            DaemonPrintOpts {
                json: true,
                verbose: false,
            },
            Some(&sock),
            true,
            &mut fallback_out,
            &failing_spawner,
        );
        assert!(fallback_code.is_none());

        let no_cfg_handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;
        let err_code = try_check_via_daemon_with(
            &dir,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                stream: false,
                ..DaemonCheckRequest::default()
            },
            DaemonPrintOpts {
                json: true,
                verbose: false,
            },
            Some(&sock),
            false,
            &mut fallback_out,
            &failing_spawner,
        );
        assert!(err_code.is_none());
        no_cfg_handle.stop();

        #[cfg(unix)]
        {
            let bin_dir = dir.join("fake-bin");
            fs::create_dir_all(&bin_dir)?;
            let probe_out = dir.join("pgid-probe.txt");
            let fake_ratchetd = bin_dir.join("ratchetd");
            let script = format!(
                "#!/bin/sh\necho \"$$:$(ps -o pgid= -p $$ | tr -d ' '):$PATH\" > '{}'\n",
                probe_out.display()
            );
            let created = Command::new("sh")
                .args([
                    "-c",
                    "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"",
                    "--",
                    &script,
                ])
                .arg(&fake_ratchetd)
                .status()?;
            assert!(created.success());
            let fake_exe = bin_dir.join("ratchet");
            let mut cmd = build_spawn_command(&fake_exe, &dir, &sock, 500, true);
            let mut child = cmd.spawn()?;
            let _ = child.wait()?;
            let recorded = fs::read_to_string(&probe_out)?;
            let parts: Vec<&str> = recorded.trim().splitn(3, ':').collect();
            assert_eq!(parts.len(), 3);
            assert_eq!(parts[0], parts[1]);
            assert_ne!(parts[2], "");
        }

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn daemon_stop_removes_stale_socket_and_sibling_pid_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-dcli-stop-{}-{nanos}", std::process::id()));
        let sock = dir.join(".ratchet/ratchetd.sock");
        let pid = ratchet_core::daemon::pid_path_for_socket(&sock);
        fs::create_dir_all(dir.join(".ratchet"))?;
        fs::write(&sock, "stale-sock")?;
        fs::write(&pid, "999999\n")?;

        let sock_s = sock.to_string_lossy().into_owned();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code =
            super::run_daemon_command(&["stop", "--socket", &sock_s], &dir, &mut out, &mut err);
        assert_eq!(code, ExitCode::Ok);
        assert!(String::from_utf8(out)?.contains("not running"));
        assert!(!sock.exists());
        assert!(!pid.exists());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn install_service_renders_and_writes_systemd_user_unit()
    -> Result<(), Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-dcli-systemd-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;

        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            super::run_daemon_command(
                &["install-service", "--print-only"],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        let printed = String::from_utf8(out)?;
        assert!(printed.contains("[Service]") && printed.contains("Restart=on-failure"));

        let bin_dir = dir.join("bin");
        fs::create_dir_all(&bin_dir)?;
        fs::write(bin_dir.join("ratchetd"), "")?;
        assert!(
            super::render_systemd_user_unit(&bin_dir.join("ratchet"))
                .contains("ratchetd\" --repo %f")
        );

        let unit_dir = dir.join("systemd-user");
        let unit_dir_s = unit_dir.to_string_lossy().into_owned();
        let fake_bin_s = dir.join("custom-ratchet").to_string_lossy().into_owned();
        let repo_s = dir.to_string_lossy().into_owned();
        let mut out2 = Vec::new();
        assert_eq!(
            super::run_daemon_command(
                &[
                    "install-service",
                    "--unit-dir",
                    &unit_dir_s,
                    "--bin",
                    &fake_bin_s,
                    "--repo",
                    &repo_s,
                    "--no-systemctl",
                ],
                &dir,
                &mut out2,
                &mut err,
            ),
            ExitCode::Ok
        );
        assert!(unit_dir.join("ratchetd@.service").is_file());
        let out2_s = String::from_utf8(out2)?;
        assert!(out2_s.contains("installed ") && out2_s.contains("systemctl --user enable --now"));

        let mut out_sys = Vec::new();
        assert_eq!(
            super::run_daemon_command(
                &["install-service", "--unit-dir", &unit_dir_s],
                &dir,
                &mut out_sys,
                &mut err,
            ),
            ExitCode::Ok
        );
        assert!(super::default_systemd_user_dir().is_some());
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn install_service_rejects_invalid_flags_and_io_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("ratchet-dcli-err-{}", std::process::id()));
        fs::create_dir_all(&dir)?;

        for bad_args in [
            &["install-service", "--unit-dir"][..],
            &["install-service", "--bin"][..],
            &["install-service", "--repo"][..],
            &["install-service", "--bogus"][..],
        ] {
            let (mut b_out, mut b_err) = (Vec::new(), Vec::new());
            assert_eq!(
                super::run_daemon_command(bad_args, &dir, &mut b_out, &mut b_err),
                ExitCode::Usage
            );
        }

        let blocker = dir.join("blocker-file");
        fs::write(&blocker, "x")?;
        let blocker_s = blocker.to_string_lossy().into_owned();
        let (mut e_out, mut e_err) = (Vec::new(), Vec::new());
        assert_eq!(
            super::run_daemon_command(
                &[
                    "install-service",
                    "--unit-dir",
                    &blocker_s,
                    "--no-systemctl"
                ],
                &dir,
                &mut e_out,
                &mut e_err,
            ),
            ExitCode::Error
        );

        let dir_as_unit = dir.join("dir-unit");
        fs::create_dir_all(dir_as_unit.join("ratchetd@.service"))?;
        let dau_s = dir_as_unit.to_string_lossy().into_owned();
        assert_eq!(
            super::run_daemon_command(
                &["install-service", "--unit-dir", &dau_s, "--no-systemctl"],
                &dir,
                &mut e_out,
                &mut e_err,
            ),
            ExitCode::Error
        );

        assert_eq!(
            super::resolve_systemd_user_dir(Some("/tmp/xdg"), Some("/tmp/h")),
            Some(std::path::PathBuf::from("/tmp/xdg/systemd/user"))
        );
        assert_eq!(
            super::resolve_systemd_user_dir(Some("  "), Some("/tmp/h")),
            Some(std::path::PathBuf::from("/tmp/h/.config/systemd/user"))
        );
        assert_eq!(super::resolve_systemd_user_dir(None, None), None);
        assert_eq!(
            super::resolve_install_exe(None, None),
            std::path::PathBuf::from("ratchet")
        );
        let (mut n_out, mut n_err) = (Vec::new(), Vec::new());
        assert_eq!(
            super::install_systemd_service_with(
                super::InstallServiceArgs::default(),
                None,
                &mut n_out,
                &mut n_err,
            ),
            ExitCode::Error
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn collect_dirty_changed_paths_handles_non_git_clean_and_dirty_repos() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-dcli-dirty-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        assert_eq!(
            super::collect_dirty_changed_paths(&dir),
            Vec::<String>::new()
        );
        let bad_git = dir.join("bad-git");
        let _ = fs::create_dir_all(&bad_git);
        let _ = fs::write(bad_git.join(".git"), "not a gitdir\n");
        assert_eq!(
            super::collect_dirty_changed_paths(&bad_git),
            Vec::<String>::new()
        );

        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status();
            assert!(st.is_ok_and(|s| s.success()));
        };
        run_git(&["init", "-q", "-b", "main"]);
        let _ = fs::write(dir.join("a.txt"), "1\n");
        run_git(&["add", "a.txt"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "init"]);
        assert_eq!(
            super::collect_dirty_changed_paths(&dir),
            Vec::<String>::new()
        );

        let _ = fs::write(dir.join("a.txt"), "2\n");
        let _ = fs::write(dir.join("u.txt"), "new\n");
        let dirty = super::collect_dirty_changed_paths(&dir);
        assert_eq!(dirty, vec![String::from("a.txt"), String::from("u.txt")]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_pool_check_verifies_reuse_and_errors() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let dir = Path::new(".");
        assert_eq!(
            super::run_daemon_command(
                &[
                    "pool-check",
                    "--program",
                    "/bin/sh",
                    "--arg",
                    "-c",
                    "--arg",
                    "sleep 5",
                    "--max-warm",
                    "1",
                    "--json",
                ],
                dir,
                &mut out,
                &mut err,
            ),
            ExitCode::Ok
        );
        assert!(String::from_utf8_lossy(&out).contains("\"reused\":1"));
        out.clear();
        assert_eq!(
            super::run_daemon_command(
                &[
                    "pool-check",
                    "--program",
                    "/bin/sh",
                    "--arg",
                    "-c",
                    "--arg",
                    "sleep 5",
                ],
                dir,
                &mut out,
                &mut err,
            ),
            ExitCode::Ok
        );
        assert!(String::from_utf8_lossy(&out).contains("pool-check: ok"));
        assert_eq!(
            super::run_daemon_command(&["pool-check"], dir, &mut out, &mut err),
            ExitCode::Usage
        );
        assert_eq!(
            super::run_daemon_command(&["pool-check", "--bad"], dir, &mut out, &mut err),
            ExitCode::Usage
        );
        assert_eq!(
            super::run_daemon_command(
                &["pool-check", "--program", "x", "--max-warm", "0"],
                dir,
                &mut out,
                &mut err,
            ),
            ExitCode::Usage
        );
        assert_eq!(
            super::run_daemon_command(
                &["pool-check", "--program", "__no_such_pool_cli_bin__"],
                dir,
                &mut out,
                &mut err,
            ),
            ExitCode::Error
        );
    }
}
