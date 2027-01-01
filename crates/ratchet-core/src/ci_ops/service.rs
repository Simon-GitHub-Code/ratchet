#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::{JsonValue, parse_json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedParallelGate {
    pub name: String,
    pub output: Vec<String>,
    pub status: String,
    pub red: bool,
}

pub(super) fn parse_parallel_status_line(line: &str) -> Option<(String, bool)> {
    let rest = line.strip_prefix("parallel: ")?;
    let (name, tail) = rest.split_once(": ")?;
    if name.is_empty() {
        return None;
    }
    let (how, dur) = tail.rsplit_once(" in ")?;
    let secs = dur.strip_suffix('s')?;
    let (whole, frac) = secs.split_once('.')?;
    if whole.is_empty()
        || frac.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if how == "green" {
        return Some((name.to_owned(), false));
    }
    let code_str = how.strip_prefix("red (exit ")?.strip_suffix(')')?;
    if !code_str.is_empty() && code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Some((name.to_owned(), true));
    }
    None
}

#[must_use]
pub fn parse_parallel_log(log: &str) -> Vec<ParsedParallelGate> {
    let lines: Vec<&str> = log.lines().collect();
    let mut found = Vec::new();
    let mut floor: usize = 0;
    for (idx, &line) in lines.iter().enumerate() {
        let Some((name, red)) = parse_parallel_status_line(line) else {
            continue;
        };
        let header = format!("==> {name} <==");
        let start = (floor..idx).rev().find(|&back| lines[back] == header);
        let output = start.map_or_else(Vec::new, |s| {
            lines[s + 1..idx].iter().map(|l| (*l).to_owned()).collect()
        });
        found.push(ParsedParallelGate {
            name,
            output,
            status: line.to_owned(),
            red,
        });
        floor = idx + 1;
    }
    found
}

pub(super) fn tail_lines(output: &[String], max_lines: usize) -> Vec<String> {
    let slice = if output.len() > max_lines {
        &output[output.len() - max_lines..]
    } else {
        output
    };
    let text = slice.join("\n");
    let char_count = text.chars().count();
    let clipped = output.len() > max_lines || char_count > RED_GATES_MAX_CHARS;
    let kept_text: String = if char_count > RED_GATES_MAX_CHARS {
        text.chars()
            .skip(char_count - RED_GATES_MAX_CHARS)
            .collect()
    } else {
        text
    };
    let mut result = Vec::new();
    if clipped {
        result.push(String::from(RED_GATES_CLIPPED));
    }
    if !kept_text.is_empty() {
        for part in kept_text.split('\n') {
            result.push(part.to_owned());
        }
    }
    result
}

#[must_use]
pub fn format_red_gates(log: &str, max_lines: usize) -> Option<String> {
    let parsed = parse_parallel_log(log);
    if !parsed.is_empty() {
        let blocks: Vec<String> = parsed
            .into_iter()
            .filter(|g| g.red)
            .map(|g| {
                let mut block = vec![format!("==> {} <==", g.name)];
                block.extend(tail_lines(&g.output, max_lines));
                block.push(g.status);
                block.join("\n")
            })
            .collect();
        return (!blocks.is_empty()).then(|| blocks.join("\n\n"));
    }
    let mut failing = Vec::new();
    let mut seen = BTreeSet::new();
    for line in log.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = parse_json(trimmed) else {
            continue;
        };
        if val.get("kind").is_some() {
            continue;
        }
        let Some(key) = val.get("key").and_then(JsonValue::as_str) else {
            continue;
        };
        let status_bad = matches!(
            val.get("status").and_then(JsonValue::as_str),
            Some("red" | "failed")
        );
        let exit_bad = val
            .get("exit")
            .and_then(JsonValue::as_i64)
            .is_some_and(|e| e != 0);
        let over_bad = val.get("over").and_then(JsonValue::as_bool) == Some(true);
        if (status_bad || exit_bad || over_bad) && seen.insert(key.to_owned()) {
            failing.push(key.to_owned());
        }
    }
    (!failing.is_empty()).then(|| failing.join("\n"))
}

// ============================================================================
// 8. CHANGED (`ratchet ci changed`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ChangedOptions {
    pub root: PathBuf,
    pub command: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedOutcome {
    pub exit_code: i32,
    pub message: Option<String>,
}

#[must_use]
pub fn run_changed(opts: &ChangedOptions) -> ChangedOutcome {
    run_changed_with_base(opts, None)
}

#[must_use]
pub fn run_changed_with_base(opts: &ChangedOptions, explicit_base: Option<&str>) -> ChangedOutcome {
    let Some((raw_prog, raw_args)) = opts.command.split_first() else {
        return ChangedOutcome {
            exit_code: 2,
            message: Some(String::from("changed: no command: name it after '--'")),
        };
    };
    let Some(base) = base_commit(&opts.root, explicit_base) else {
        return ChangedOutcome {
            exit_code: 0,
            message: Some(String::from(
                "changed: green: there is no commit to compare the tree with; nothing is judged",
            )),
        };
    };
    let biting = env_non_empty(BITING_ENV).is_some();
    if is_adoption(&opts.root, &base) && !biting {
        let short_base: String = base.chars().take(9).collect();
        return ChangedOutcome {
            exit_code: 0,
            message: Some(format!(
                "changed: green: the base {short_base} holds no {BINDING_PATH}, so this change is the adoption and every line is new against it; nothing is judged as changed, and tier 2 judges the whole tree"
            )),
        };
    }
    let prog = raw_prog.replace("{base}", &base);
    let args: Vec<String> = raw_args
        .iter()
        .map(|w| w.replace("{base}", &base))
        .collect();
    match Command::new(&prog)
        .args(&args)
        .current_dir(&opts.root)
        .env(BASE_ENV, &base)
        .status()
    {
        Ok(status) => ChangedOutcome {
            exit_code: status.code().unwrap_or(1),
            message: None,
        },
        Err(err) => ChangedOutcome {
            exit_code: 127,
            message: Some(format!("changed: cannot run {prog}: {err}")),
        },
    }
}

// ============================================================================
// 9. WITH SERVICE (`ratchet ci with-service`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedServiceUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// # Errors
/// Returns an error if the URL scheme is unsupported or the host/port cannot be parsed.
pub fn parse_service_url(raw: &str) -> Result<ParsedServiceUrl, String> {
    let (scheme, after_scheme) = raw
        .split_once("://")
        .ok_or_else(|| format!("--ready '{raw}' is not an http, https, or tcp URL"))?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "http" | "https" | "tcp") {
        return Err(format!("--ready '{raw}' is not an http or https URL"));
    }
    let (authority, path_and_query) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, "/"),
    };
    let default_port = match scheme_lower.as_str() {
        "https" => 443,
        _ => 80,
    };
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (h, after_bracket) = rest
            .split_once(']')
            .ok_or_else(|| format!("--ready '{raw}' has invalid IPv6 host"))?;
        let p = if let Some(p_str) = after_bracket.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| format!("--ready '{raw}' has invalid port"))?
        } else {
            default_port
        };
        (h.to_owned(), p)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| format!("--ready '{raw}' has invalid port"))?;
        (h.to_owned(), p)
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() {
        return Err(format!("--ready '{raw}' has empty host"));
    }
    Ok(ParsedServiceUrl {
        scheme: scheme_lower,
        host,
        port,
        path_and_query: path_and_query.to_owned(),
    })
}

pub(super) fn bind_ephemeral_port(addr: &str) -> Result<u16, String> {
    TcpListener::bind(addr)
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("failed to bind free port: {e}"))
}

/// # Errors
/// Returns an error if no loopback TCP port can be bound.
pub fn pick_free_port() -> Result<u16, String> {
    bind_ephemeral_port("127.0.0.1:0")
}

pub(super) fn first_resolved_addr(
    addr: Option<SocketAddr>,
    host: &str,
    port: u16,
) -> Result<SocketAddr, String> {
    addr.ok_or_else(|| format!("no address resolved for {host}:{port}"))
}

pub(super) fn resolve_socket_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let mut addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {host}:{port}: {e}"))?;
    first_resolved_addr(addrs.next(), host, port)
}

pub(super) fn format_http_host_header(parsed: &ParsedServiceUrl) -> String {
    if parsed.host.contains(':') {
        format!("[{}]:{}", parsed.host, parsed.port)
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    }
}

/// # Errors
/// Returns an error string describing why the readiness probe failed.
pub fn probe_ready_url(url: &str, timeout: Duration) -> Result<(), String> {
    let parsed = parse_service_url(url)?;
    let addr = resolve_socket_addr(&parsed.host, parsed.port)?;
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("OSError: {e}"))?;
    if matches!(parsed.scheme.as_str(), "tcp" | "https") {
        return Ok(());
    }
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let host_header = format_http_host_header(&parsed);
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\r\n",
        parsed.path_and_query
    );
    let io_res = stream.write_all(req.as_bytes()).and_then(|()| {
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line)?;
        Ok(status_line)
    });
    let status_line = io_res.map_err(|e| format!("OSError: {e}"))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("BadStatusLine: {}", status_line.trim()))?;
    if status_code < 400 {
        Ok(())
    } else {
        Err(format!("HTTP {status_code}"))
    }
}

pub(super) fn is_url_listening(url: &str) -> bool {
    parse_service_url(url)
        .ok()
        .and_then(|parsed| resolve_socket_addr(&parsed.host, parsed.port).ok())
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok())
}

#[derive(Debug, Clone)]
pub struct WithServiceOptions {
    pub root: PathBuf,
    pub boot: String,
    pub ready: String,
    pub timeout_secs: f64,
    pub env_pairs: Vec<(String, String)>,
    pub refuses: Vec<String>,
    pub graceful_secs: Option<f64>,
    pub signal_after_secs: f64,
    pub loopback_only: bool,
    pub listens: Vec<String>,
    pub command: Vec<String>,
}

/// Validate a `--listens` spec (IP address, `ip:port`, or `{port}` template).
///
/// # Errors
/// Returns a diagnostic message when the spec is neither an IP address nor a socket address.
pub fn validate_listen_spec(spec: &str) -> Result<(), String> {
    let expanded = spec.replace(PORT_TOKEN, "80");
    if expanded.parse::<SocketAddr>().is_ok() || expanded.parse::<IpAddr>().is_ok() {
        Ok(())
    } else {
        Err(format!(
            "invalid --listens target '{spec}': expected an IP address or ip:port"
        ))
    }
}

pub(super) fn parse_listen_target(spec: &str, default_port: u16) -> Result<SocketAddr, String> {
    if let Ok(addr) = spec.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = spec.parse::<IpAddr>() {
        let connect_ip = if ip.is_unspecified() {
            match ip {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            }
        } else {
            ip
        };
        return Ok(SocketAddr::new(connect_ip, default_port));
    }
    Err(format!("invalid --listens target '{spec}'"))
}

pub(super) fn unmap_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

pub(super) fn decode_hex_bytes(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for idx in (0..hex.len()).step_by(2) {
        let byte = u8::from_str_radix(&hex[idx..idx + 2], 16).ok()?;
        out.push(byte);
    }
    Some(out)
}

pub(super) fn decode_proc_hex_addr(field: &str) -> Option<(IpAddr, u16)> {
    let (hex_ip, hex_port) = field.rsplit_once(':')?;
    let port = u16::from_str_radix(hex_port, 16).ok()?;
    let raw = decode_hex_bytes(hex_ip)?;
    if raw.len() == 4 {
        let word = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let be = word.to_be_bytes();
        return Some((IpAddr::V4(Ipv4Addr::from(be)), port));
    }
    if raw.len() == 16 {
        let mut octets = [0u8; 16];
        for chunk_idx in 0..4 {
            let off = chunk_idx * 4;
            let word = u32::from_ne_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
            octets[off..off + 4].copy_from_slice(&word.to_be_bytes());
        }
        return Some((unmap_ip(IpAddr::V6(Ipv6Addr::from(octets))), port));
    }
    None
}

pub(super) fn parse_proc_tcp_listeners(content: &str) -> BTreeMap<String, (IpAddr, u16)> {
    let mut found = BTreeMap::new();
    for line in content.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.get(3) == Some(&"0A")
            && let Some(local) = fields.get(1)
            && let Some(inode) = fields.get(9)
            && let Some(endpoint) = decode_proc_hex_addr(local)
        {
            found.insert(format!("socket:[{inode}]"), endpoint);
        }
    }
    found
}

pub(super) fn read_proc_tcp_table_at(
    proc_root: &Path,
    pid: u32,
) -> BTreeMap<String, (IpAddr, u16)> {
    let mut table = BTreeMap::new();
    for kind in ["tcp", "tcp6"] {
        let path = proc_root.join(pid.to_string()).join("net").join(kind);
        if let Ok(text) = fs::read_to_string(path) {
            table.extend(parse_proc_tcp_listeners(&text));
        }
    }
    table
}

pub(super) fn parse_proc_stat_entry(stat: &str) -> Option<(u32, u32)> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X") {
        return None;
    }
    let ppid = fields.next()?.parse::<u32>().ok()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    Some((ppid, pgrp))
}

pub(super) fn collect_service_sockets_at(proc_root: &Path, group_pid: u32) -> BTreeSet<String> {
    let mut procs: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
    let Ok(entries) = fs::read_dir(proc_root) else {
        return BTreeSet::new();
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Ok(stat) = fs::read_to_string(entry.path().join("stat"))
            && let Some(info) = parse_proc_stat_entry(&stat)
        {
            procs.insert(pid, info);
        }
    }
    let mut ours = BTreeSet::new();
    ours.insert(group_pid);
    for (&pid, &(_, pgrp)) in &procs {
        if pgrp == group_pid {
            ours.insert(pid);
        }
    }
    loop {
        let mut added = false;
        for (&pid, &(ppid, _)) in &procs {
            if ours.contains(&ppid) && ours.insert(pid) {
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    let mut sockets = BTreeSet::new();
    for pid in ours {
        let Ok(fds) = fs::read_dir(proc_root.join(pid.to_string()).join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path())
                && let Some(link) = target.to_str()
                && link.starts_with("socket:[")
            {
                sockets.insert(link.to_owned());
            }
        }
    }
    sockets
}

pub(super) fn judge_loopback_listeners(
    table: &BTreeMap<String, (IpAddr, u16)>,
    service_sockets: &BTreeSet<String>,
    ready_port: u16,
    declared_specs: &[String],
) -> Vec<String> {
    let declared: BTreeSet<IpAddr> = declared_specs
        .iter()
        .filter_map(|spec| {
            spec.parse::<SocketAddr>()
                .map(|s| unmap_ip(s.ip()))
                .or_else(|_| spec.parse::<IpAddr>().map(unmap_ip))
                .ok()
        })
        .collect();
    let mut endpoints: Vec<(IpAddr, u16)> = service_sockets
        .iter()
        .filter_map(|link| table.get(link).copied())
        .collect();
    if !endpoints.iter().any(|&(_, p)| p == ready_port) {
        for &(ip, port) in table.values() {
            if port == ready_port && !endpoints.contains(&(ip, port)) {
                endpoints.push((ip, port));
            }
        }
    }
    let mut refused = Vec::new();
    for (ip, port) in endpoints {
        if !ip.is_loopback() && !declared.contains(&ip) {
            let scope = if ip.is_unspecified() {
                "every interface"
            } else {
                "not a loopback address"
            };
            refused.push(format!(
                "the product listened on {ip}:{port}, {scope}, when it first answered, so the network could reach it around the command after --; pass {HOST_TOKEN}, which stands for the ready URL's host, in the boot line where the product takes its address, or declare the address with --listens"
            ));
        }
    }
    refused
}

pub(super) fn check_loopback_only(
    group_pid: u32,
    ready_url: &str,
    declared_specs: &[String],
    loopback_only: bool,
) -> Vec<String> {
    if !loopback_only {
        return Vec::new();
    }
    let proc_root = Path::new("/proc");
    let ready_port = parse_service_url(ready_url).map_or(80, |u| u.port);
    let table = read_proc_tcp_table_at(proc_root, std::process::id());
    let sockets = collect_service_sockets_at(proc_root, group_pid);
    judge_loopback_listeners(&table, &sockets, ready_port, declared_specs)
}

pub(super) fn check_listens_specs(ready_url: &str, listens: &[String]) -> Vec<String> {
    let default_port = parse_service_url(ready_url).map_or(80, |u| u.port);
    let mut problems = Vec::new();
    for spec in listens {
        match parse_listen_target(spec, default_port) {
            Ok(addr) => {
                if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_err() {
                    problems.push(format!(
                        "expected listener {spec} ({addr}) did not accept a connection"
                    ));
                }
            }
            Err(err) => problems.push(err),
        }
    }
    problems
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithServiceOutcome {
    pub exit_code: i32,
    pub problems: Vec<String>,
}

pub(super) struct ProcessGroupGuard {
    child: Child,
    reaped: bool,
}

impl ProcessGroupGuard {
    fn stop_group(&mut self) {
        self.stop_group_with_grace(Duration::from_secs(2));
    }

    fn send_sigterm(&mut self) -> Result<Instant, String> {
        if let Ok(Some(st)) = self.child.try_wait() {
            self.reaped = true;
            return Err(format!(
                "the service exited with code {} before it was signalled",
                st.code().unwrap_or(1)
            ));
        }
        let pid = self.child.id();
        #[cfg(unix)]
        {
            let pgid_arg = format!("-{pid}");
            let _ = Command::new("kill")
                .args(["-TERM", "--", &pgid_arg])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        Ok(Instant::now())
    }

    fn wait_after_sigterm(&mut self, grace: Duration, signalled: Instant) -> Result<(), String> {
        let deadline = signalled + grace;
        while Instant::now() < deadline {
            if let Ok(Some(st)) = self.child.try_wait() {
                self.reaped = true;
                if st.success() {
                    return Ok(());
                }
                return Err(format!(
                    "the service exited with code {} (not 0) after SIGTERM",
                    st.code().unwrap_or(1)
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
        self.stop_group_with_grace(Duration::ZERO);
        Err(format!(
            "the service was still running {}s after SIGTERM",
            format_compact_f64(grace.as_secs_f64())
        ))
    }

    fn stop_group_graceful(&mut self, grace: Duration) -> Result<(), String> {
        let signalled = self.send_sigterm()?;
        self.wait_after_sigterm(grace, signalled)
    }

    pub(super) fn stop_group_with_grace(&mut self, grace: Duration) {
        if self.reaped {
            return;
        }
        let pid = self.child.id();
        #[cfg(unix)]
        {
            let pgid_arg = format!("-{pid}");
            let signal_pgroup = |sig: &str| {
                Command::new("kill")
                    .args([sig, "--", &pgid_arg])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            };
            let _ = signal_pgroup("-TERM");
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if !self.reaped && matches!(self.child.try_wait(), Ok(Some(_))) {
                    self.reaped = true;
                }
                if self.reaped && !signal_pgroup("-0") {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
            let _ = signal_pgroup("-KILL");
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.stop_group();
    }
}

pub(super) fn spawn_boot_service(
    boot: &str,
    root: &Path,
    envs: &BTreeMap<String, String>,
    log_path: &Path,
) -> Result<ProcessGroupGuard, String> {
    let (log_out, log_err) = File::create(log_path)
        .and_then(|out| Ok((out.try_clone()?, out)))
        .map_err(|e| format!("cannot create boot log {}: {e}", log_path.display()))?;
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(boot)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .env_clear()
        .envs(envs);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot spawn boot command `{boot}`: {e}"))?;
    Ok(ProcessGroupGuard {
        child,
        reaped: false,
    })
}

pub(super) fn format_boot_tail(log_path: &Path, exited: bool) -> Vec<String> {
    let raw = fs::read_to_string(log_path).unwrap_or_default();
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return vec![String::from(
            "boot output: none, the boot command printed nothing",
        )];
    }
    if !exited {
        let start = lines.len().saturating_sub(SERVICE_TAIL_LINES);
        let mut out = vec![String::from("boot output (tail):")];
        for l in &lines[start..] {
            out.push(format!("  {l}"));
        }
        return out;
    }
    let mut out = vec![String::from("boot output:")];
    if lines.len() > SERVICE_HEAD_LINES + SERVICE_TAIL_LINES {
        let left = lines.len() - SERVICE_HEAD_LINES - SERVICE_TAIL_LINES;
        for l in &lines[..SERVICE_HEAD_LINES] {
            out.push(format!("  {l}"));
        }
        out.push(format!("... {left} lines left out ..."));
        for l in &lines[lines.len() - SERVICE_TAIL_LINES..] {
            out.push(format!("  {l}"));
        }
    } else {
        for l in &lines {
            out.push(format!("  {l}"));
        }
    }
    out
}

pub(super) fn contains_word_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let n_bytes = needle.as_bytes();
    if n_bytes.is_empty() || n_bytes.len() > bytes.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let left_ok = idx == 0 || !is_word(bytes[idx - 1]);
        let right_idx = idx + n_bytes.len();
        let right_ok = right_idx == bytes.len() || !is_word(bytes[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

pub(super) struct ReadyPollResult {
    pub(super) not_ready: Option<String>,
    pub(super) exited: bool,
    pub(super) early_code: Option<i32>,
}

pub(super) fn wait_for_service_ready(
    guard: &mut ProcessGroupGuard,
    boot: &str,
    ready: &str,
    root: &Path,
    timeout_secs: f64,
) -> ReadyPollResult {
    let started = Instant::now();
    let timeout = Duration::from_secs_f64(timeout_secs.max(0.0));
    loop {
        if let Ok(Some(st)) = guard.child.try_wait() {
            let code = st.code().unwrap_or(1);
            return ReadyPollResult {
                not_ready: Some(format!(
                    "the service exited with code {code} before {ready} answered, {:.1}s after `{boot}` started in {}",
                    started.elapsed().as_secs_f64(),
                    root.display()
                )),
                exited: true,
                early_code: Some(code),
            };
        }
        match probe_ready_url(ready, Duration::from_secs(2)) {
            Ok(()) => {
                return ReadyPollResult {
                    not_ready: None,
                    exited: false,
                    early_code: None,
                };
            }
            Err(seen) => {
                if started.elapsed() >= timeout {
                    return ReadyPollResult {
                        not_ready: Some(format!(
                            "{ready} did not answer within {}s; the last probe saw {seen}",
                            format_compact_f64(timeout_secs)
                        )),
                        exited: false,
                        early_code: None,
                    };
                }
                thread::sleep(Duration::from_millis(SERVICE_POLL_MS));
            }
        }
    }
}

pub(super) fn evaluate_refusal(
    name: &str,
    invalid: bool,
    poll: &ReadyPollResult,
    log_path: &Path,
    timeout_secs: f64,
) -> Vec<String> {
    let cause = if invalid {
        format!("with invalid {name}")
    } else {
        format!("without {name}")
    };
    let output = fs::read_to_string(log_path).unwrap_or_default();
    if poll.not_ready.is_none() {
        return vec![format!(
            "the service became ready {cause}: it did not refuse"
        )];
    }
    let Some(code) = poll.early_code else {
        return vec![format!(
            "the service neither refused nor became ready within {}s {cause}",
            format_compact_f64(timeout_secs)
        )];
    };
    if code == 0 {
        return vec![format!(
            "the service exited with code 0 {cause}: a refusal is non-zero"
        )];
    }
    if !contains_word_token(&output, name) {
        return vec![format!(
            "the service exited with code {code} {cause} but did not name it"
        )];
    }
    Vec::new()
}

pub(super) struct ExpandedServicePlan {
    boot: String,
    ready: String,
    listens: Vec<String>,
    command: Vec<String>,
    envs: BTreeMap<String, String>,
    refuse: Option<(String, bool)>,
}

pub(super) fn prepare_service_plan(
    opts: &WithServiceOptions,
    picked: bool,
    refuse_spec: Option<&str>,
    bind_addr: &str,
) -> Result<ExpandedServicePlan, String> {
    let mut envs: BTreeMap<String, String> = env::vars().collect();
    if picked {
        let port = bind_ephemeral_port(bind_addr)?;
        envs.insert(String::from("PORT"), port.to_string());
    }
    let port_val = envs
        .get("PORT")
        .cloned()
        .unwrap_or_else(|| String::from(PORT_TOKEN));
    let ready_with_port = opts.ready.replace(PORT_TOKEN, &port_val);
    let host_val = parse_service_url(&ready_with_port)
        .map(|u| u.host)
        .unwrap_or_default();
    let expand = |text: &str| {
        text.replace(PORT_TOKEN, &port_val)
            .replace(HOST_TOKEN, &host_val)
    };
    let boot = expand(&opts.boot);
    let ready = expand(&opts.ready);
    envs.insert(String::from(READY_ENV), ready.clone());
    for (k, v) in &opts.env_pairs {
        envs.insert(k.clone(), expand(v));
    }
    let refuse = refuse_spec.map(|spec| {
        if let Some((n, v)) = spec.split_once('=') {
            envs.insert(n.to_owned(), expand(v));
            (n.to_owned(), true)
        } else {
            envs.remove(spec);
            (spec.to_owned(), false)
        }
    });
    let listens = opts.listens.iter().map(|s| expand(s)).collect();
    let command = opts.command.iter().map(|w| expand(w)).collect();
    Ok(ExpandedServicePlan {
        boot,
        ready,
        listens,
        command,
        envs,
        refuse,
    })
}

pub(super) fn attempt_with_service(
    opts: &WithServiceOptions,
    picked: bool,
    refuse_spec: Option<&str>,
) -> (i32, Vec<String>, bool) {
    attempt_with_service_on(opts, picked, refuse_spec, "127.0.0.1:0")
}

pub(super) fn prepare_unoccupied_plan(
    opts: &WithServiceOptions,
    picked: bool,
    refuse_spec: Option<&str>,
    bind_addr: &str,
    mut is_busy: impl FnMut(&str) -> bool,
) -> Result<ExpandedServicePlan, String> {
    let attempts = if picked { 5 } else { 1 };
    let mut last_ready = String::new();
    for _ in 0..attempts {
        let plan = prepare_service_plan(opts, picked, refuse_spec, bind_addr)?;
        if !is_busy(&plan.ready) {
            return Ok(plan);
        }
        last_ready = plan.ready;
    }
    Err(format!(
        "{last_ready} already answers before the boot: free the port or use {{port}}"
    ))
}

pub(super) struct HeldRequest {
    stream: TcpStream,
    last_byte: u8,
    target: crate::quality_ops::LoadTarget,
}

impl HeldRequest {
    fn finish(mut self, deadline: Instant) -> Result<(), String> {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(50));
        let _ = self.stream.set_write_timeout(Some(remaining));
        let _ = self.stream.set_read_timeout(Some(remaining));
        let _ = self.stream.write_all(&[self.last_byte]);
        let mut response = Vec::new();
        let _ = self.stream.read_to_end(&mut response);
        let first_line = String::from_utf8_lossy(&response)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned();
        let status = first_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| {
                format!(
                    "held request {} was dropped during graceful shutdown: '{}'",
                    self.target.label(),
                    first_line
                )
            })?;
        if self.target.accepts(status) {
            Ok(())
        } else {
            Err(format!(
                "held request {} answered HTTP {status} during graceful shutdown",
                self.target.label()
            ))
        }
    }
}

pub(super) fn write_atomic_marker(path: &Path, content: &str) {
    let mut pending = path.as_os_str().to_os_string();
    pending.push(".pending");
    let pending_path = PathBuf::from(pending);
    let _ = fs::write(&pending_path, content).and_then(|()| fs::rename(&pending_path, path));
}

pub(super) fn open_held_request(sending_path: &Path, timeout: Duration) -> Option<HeldRequest> {
    let raw = fs::read_to_string(sending_path).ok()?;
    let target = raw
        .lines()
        .filter_map(|l| crate::quality_ops::parse_load_target(l).ok())
        .find(|t| t.body.as_deref().is_some_and(|b| !b.is_empty()))?;
    let body = target.body.as_deref()?;
    let parsed = parse_service_url(&target.url).ok()?;
    let addr = resolve_socket_addr(&parsed.host, parsed.port).ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        target.method,
        parsed.path_and_query,
        parsed.host,
        parsed.port,
        body.len()
    );
    let mut head = req.into_bytes();
    head.extend_from_slice(&body[..body.len() - 1]);
    stream.write_all(&head).ok()?;
    Some(HeldRequest {
        stream,
        last_byte: body[body.len() - 1],
        target,
    })
}

pub(super) fn wait_for_sending_or_exit(
    child: &mut Child,
    sending: &Path,
    timeout_secs: f64,
) -> Option<i32> {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.05));
    while !sending.exists() {
        if let Ok(Some(st)) = child.try_wait() {
            return Some(st.code().unwrap_or(1));
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

pub(super) fn wait_until_signal_or_exit(child: &mut Child, signal_after_secs: f64) -> Option<i32> {
    let signal_at = Instant::now() + Duration::from_secs_f64(signal_after_secs.max(0.01));
    while Instant::now() < signal_at {
        if let Ok(Some(st)) = child.try_wait() {
            return Some(st.code().unwrap_or(1));
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

pub(super) fn run_graceful_command(
    guard: &mut ProcessGroupGuard,
    opts: &WithServiceOptions,
    plan: &ExpandedServicePlan,
    grace: Duration,
) -> (i32, Vec<String>) {
    let Some((prog, args)) = plan.command.split_first() else {
        let problems: Vec<String> = guard.stop_group_graceful(grace).err().into_iter().collect();
        return (i32::from(!problems.is_empty()), problems);
    };
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let scratch = env::temp_dir().join(format!("ratchet-graceful-{}-{seq}", std::process::id()));
    let _ = fs::create_dir_all(&scratch);
    let stopping = scratch.join("stopping");
    let sending = scratch.join("sending");
    let holding = crate::quality_ops::holding_marker_path(&sending);
    let mut cmd_envs = plan.envs.clone();
    cmd_envs.insert(
        String::from(STOPPING_ENV),
        stopping.to_string_lossy().into_owned(),
    );
    cmd_envs.insert(
        String::from(SENDING_ENV),
        sending.to_string_lossy().into_owned(),
    );
    cmd_envs.insert(
        String::from(HOLD_WITHIN_ENV),
        format_compact_f64(opts.timeout_secs),
    );
    let mut child = match Command::new(prog)
        .args(args)
        .current_dir(&opts.root)
        .env_clear()
        .envs(&cmd_envs)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let problems = vec![format!("cannot run {prog}: {e}")];
            let _ = guard.stop_group_graceful(grace);
            let _ = fs::remove_dir_all(&scratch);
            return (127, problems);
        }
    };
    let early_exit = wait_for_sending_or_exit(&mut child, &sending, opts.timeout_secs);
    let mut problems = Vec::new();
    let cmd_code = if let Some(code) = early_exit {
        if let Err(err) = guard.stop_group_graceful(grace) {
            problems.push(err);
        }
        code
    } else if !sending.exists() {
        write_atomic_marker(&stopping, "stopping\n");
        let _ = child.kill();
        let _ = child.wait();
        let _ = guard.stop_group_graceful(grace);
        problems.push(format!(
            "the command did not start sending within {}s: expected it to create ${SENDING_ENV}",
            format_compact_f64(opts.timeout_secs)
        ));
        1
    } else {
        let held = open_held_request(
            &sending,
            Duration::from_secs_f64(opts.timeout_secs.max(0.5)),
        );
        write_atomic_marker(&holding, if held.is_some() { "held" } else { "" });
        let mut exited_code = wait_until_signal_or_exit(&mut child, opts.signal_after_secs);
        write_atomic_marker(&stopping, "stopping\n");
        if held.is_some() && exited_code.is_none() {
            exited_code = wait_until_signal_or_exit(&mut child, opts.timeout_secs.min(1.0));
        }
        match guard.send_sigterm() {
            Ok(signalled) => {
                let deadline = signalled + grace;
                if let Some(req) = held {
                    thread::sleep(Duration::from_millis(20));
                    if let Err(err) = req.finish(deadline) {
                        problems.push(err);
                    }
                }
                if let Err(err) = guard.wait_after_sigterm(grace, signalled) {
                    problems.push(err);
                }
            }
            Err(err) => problems.push(err),
        }
        exited_code.unwrap_or_else(|| child.wait().ok().and_then(|st| st.code()).unwrap_or(1))
    };
    let _ = fs::remove_dir_all(&scratch);
    let exit_code = if cmd_code != 0 {
        cmd_code
    } else {
        i32::from(!problems.is_empty())
    };
    (exit_code, problems)
}

pub(super) fn attempt_with_service_on(
    opts: &WithServiceOptions,
    picked: bool,
    refuse_spec: Option<&str>,
    bind_addr: &str,
) -> (i32, Vec<String>, bool) {
    let plan = match prepare_unoccupied_plan(opts, picked, refuse_spec, bind_addr, is_url_listening)
    {
        Ok(p) => p,
        Err(e) => return (1, vec![e], false),
    };
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let log_path = env::temp_dir().join(format!(
        "ratchet-with-service-{}-{seq}.log",
        std::process::id()
    ));
    let mut problems = Vec::new();
    let mut exit_code;
    let exited;
    {
        let mut guard = match spawn_boot_service(&plan.boot, &opts.root, &plan.envs, &log_path) {
            Ok(g) => g,
            Err(e) => {
                let _ = fs::remove_file(&log_path);
                return (1, vec![e], false);
            }
        };
        let poll = wait_for_service_ready(
            &mut guard,
            &plan.boot,
            &plan.ready,
            &opts.root,
            opts.timeout_secs,
        );
        exited = poll.exited;
        if let Some((ref name, invalid)) = plan.refuse {
            problems = evaluate_refusal(name, invalid, &poll, &log_path, opts.timeout_secs);
            exit_code = i32::from(!problems.is_empty());
        } else if let Some(err) = poll.not_ready {
            problems.push(err);
            exit_code = 1;
        } else {
            problems.extend(check_listens_specs(&plan.ready, &plan.listens));
            problems.extend(check_loopback_only(
                guard.child.id(),
                &plan.ready,
                &plan.listens,
                opts.loopback_only,
            ));
            if !problems.is_empty() {
                exit_code = 1;
            } else if let Some(grace_secs) = opts.graceful_secs {
                let (code, grace_problems) = run_graceful_command(
                    &mut guard,
                    opts,
                    &plan,
                    Duration::from_secs_f64(grace_secs),
                );
                exit_code = code;
                problems.extend(grace_problems);
            } else if let Some((prog, args)) = plan.command.split_first() {
                match Command::new(prog)
                    .args(args)
                    .current_dir(&opts.root)
                    .env_clear()
                    .envs(&plan.envs)
                    .status()
                {
                    Ok(st) => exit_code = st.code().unwrap_or(1),
                    Err(e) => {
                        problems.push(format!("cannot run {prog}: {e}"));
                        exit_code = 127;
                    }
                }
            } else {
                exit_code = 0;
            }
        }
        guard.stop_group();
    }
    if is_url_listening(&plan.ready) {
        exit_code = 1;
        problems.push(format!("{} still answers after the stop", plan.ready));
    }
    if !problems.is_empty() {
        problems.extend(format_boot_tail(&log_path, exited));
    }
    let _ = fs::remove_file(&log_path);
    (exit_code, problems, exited)
}

#[must_use]
pub fn run_with_service(opts: &WithServiceOptions) -> WithServiceOutcome {
    let picked = opts.boot.contains(PORT_TOKEN)
        || opts.ready.contains(PORT_TOKEN)
        || opts.listens.iter().any(|l| l.contains(PORT_TOKEN))
        || opts.command.iter().any(|c| c.contains(PORT_TOKEN))
        || opts.env_pairs.iter().any(|(_, v)| v.contains(PORT_TOKEN));
    if !opts.refuses.is_empty() {
        let mut all_problems = Vec::new();
        for spec in &opts.refuses {
            let (_, probs, _) = attempt_with_service(opts, picked, Some(spec));
            all_problems.extend(probs);
        }
        return WithServiceOutcome {
            exit_code: i32::from(!all_problems.is_empty()),
            problems: all_problems,
        };
    }
    let (mut code, mut problems, exited) = attempt_with_service(opts, picked, None);
    if exited && picked {
        let (retry_code, retry_problems, _) = attempt_with_service(opts, picked, None);
        code = retry_code;
        problems = retry_problems;
    }
    WithServiceOutcome {
        exit_code: code,
        problems,
    }
}
