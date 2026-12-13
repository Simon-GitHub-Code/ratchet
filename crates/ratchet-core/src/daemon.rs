use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig};
use crate::crypto::{encode_hex, sha256};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandOutput;
use crate::telemetry::emit_gate_run_telemetry;
use crate::workspace::{
    FileFingerprintCache, WorkspaceGraph, effective_command_hash, list_workspace_files,
    list_workspace_files_with_meta,
};

pub const DAEMON_SOCK_ENV: &str = "RATCHET_DAEMON_SOCK";
pub const DAEMON_AUTO_ENV: &str = "RATCHET_DAEMON";
pub const DEFAULT_SOCKET_REL: &str = ".ratchet/ratchetd.sock";
pub const DEFAULT_CACHE_REL: &str = ".ratchet/daemon-cache.json";
pub const DEFAULT_POLL_MS: u64 = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonError {
    Io(String),
    Protocol(String),
    AlreadyRunning(PathBuf),
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "daemon I/O error: {msg}"),
            Self::Protocol(msg) => write!(f, "daemon protocol error: {msg}"),
            Self::AlreadyRunning(path) => {
                write!(f, "daemon already running at {}", path.display())
            }
        }
    }
}

impl std::error::Error for DaemonError {}

impl From<std::io::Error> for DaemonError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<crate::json::JsonError> for DaemonError {
    fn from(err: crate::json::JsonError) -> Self {
        Self::Protocol(err.to_string())
    }
}

#[must_use]
pub fn resolve_socket_path(repo_root: &Path, env_override: Option<&str>) -> PathBuf {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    repo_root.join(DEFAULT_SOCKET_REL)
}

#[must_use]
pub fn default_socket_path(repo_root: &Path) -> PathBuf {
    resolve_socket_path(repo_root, std::env::var(DAEMON_SOCK_ENV).ok().as_deref())
}

#[must_use]
pub fn pid_path_for_socket(socket_path: &Path) -> PathBuf {
    socket_path.with_extension("pid")
}

#[must_use]
pub fn cache_path_for_repo(repo_root: &Path) -> PathBuf {
    repo_root.join(DEFAULT_CACHE_REL)
}

#[must_use]
pub fn command_hash(command: &str) -> String {
    encode_hex(&sha256(command.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGateEntry {
    pub gate_name: String,
    pub tier: String,
    pub command: String,
    pub command_hash: String,
    pub input_fingerprint: String,
    pub passed: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
}

impl CachedGateEntry {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("gate_name"),
                JsonValue::Str(self.gate_name.clone()),
            ),
            (String::from("tier"), JsonValue::Str(self.tier.clone())),
            (
                String::from("command"),
                JsonValue::Str(self.command.clone()),
            ),
            (
                String::from("command_hash"),
                JsonValue::Str(self.command_hash.clone()),
            ),
            (
                String::from("input_fingerprint"),
                JsonValue::Str(self.input_fingerprint.clone()),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("exit_code"),
                JsonValue::I64(i64::from(self.exit_code)),
            ),
            (
                String::from("duration_ms"),
                JsonValue::U64(self.duration_ms),
            ),
            (String::from("stdout"), JsonValue::Str(self.stdout.clone())),
            (String::from("stderr"), JsonValue::Str(self.stderr.clone())),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Option<Self> {
        Some(Self {
            gate_name: val.get("gate_name")?.as_str()?.to_owned(),
            tier: val.get("tier")?.as_str()?.to_owned(),
            command: val.get("command")?.as_str()?.to_owned(),
            command_hash: val.get("command_hash")?.as_str()?.to_owned(),
            input_fingerprint: val.get("input_fingerprint")?.as_str()?.to_owned(),
            passed: val.get("passed")?.as_bool()?,
            exit_code: i32::try_from(val.get("exit_code")?.as_i64()?).ok()?,
            duration_ms: val.get("duration_ms")?.as_u64()?,
            stdout: val
                .get("stdout")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned(),
            stderr: val
                .get("stderr")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonCacheDisk {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub prewarmed: u64,
    pub entries: BTreeMap<String, CachedGateEntry>,
}

impl DaemonCacheDisk {
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(val) = parse_json(&text) else {
            return Self::default();
        };
        let mut entries = BTreeMap::new();
        for item in val
            .get("entries")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(entry) = CachedGateEntry::from_json_value(item) {
                entries.insert(entry.gate_name.clone(), entry);
            }
        }
        Self {
            cache_hits: val
                .get("cache_hits")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            cache_misses: val
                .get("cache_misses")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            prewarmed: val
                .get("prewarmed")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            entries,
        }
    }

    pub fn save(&self, path: &Path) {
        let _ = path.parent().map(fs::create_dir_all);
        let items: Vec<JsonValue> = self
            .entries
            .values()
            .map(CachedGateEntry::to_json_value)
            .collect();
        let json = JsonValue::Object(vec![
            (String::from("cache_hits"), JsonValue::U64(self.cache_hits)),
            (
                String::from("cache_misses"),
                JsonValue::U64(self.cache_misses),
            ),
            (String::from("prewarmed"), JsonValue::U64(self.prewarmed)),
            (String::from("entries"), JsonValue::Array(items)),
        ])
        .to_json();
        let tmp = path.with_extension("json.tmp");
        let _ = fs::write(&tmp, format!("{json}\n")).and_then(|()| fs::rename(&tmp, path));
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn hit_rate(&self) -> f64 {
        let total = self.cache_hits.saturating_add(self.cache_misses);
        if total == 0 {
            0.0
        } else {
            (self.cache_hits as f64) / (total as f64)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonGateResult {
    pub name: String,
    pub tier: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub over_ceiling: bool,
    pub cache_hit: bool,
    pub stdout: String,
    pub stderr: String,
}

impl DaemonGateResult {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("name"), JsonValue::Str(self.name.clone())),
            (String::from("tier"), JsonValue::Str(self.tier.clone())),
            (
                String::from("command"),
                JsonValue::Str(self.command.clone()),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("exit_code"),
                JsonValue::I64(i64::from(self.exit_code)),
            ),
            (
                String::from("duration_ms"),
                JsonValue::U64(self.duration_ms),
            ),
            (
                String::from("over_ceiling"),
                JsonValue::Bool(self.over_ceiling),
            ),
            (String::from("cache_hit"), JsonValue::Bool(self.cache_hit)),
            (String::from("stdout"), JsonValue::Str(self.stdout.clone())),
            (String::from("stderr"), JsonValue::Str(self.stderr.clone())),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Option<Self> {
        Some(Self {
            name: val.get("name")?.as_str()?.to_owned(),
            tier: val.get("tier")?.as_str()?.to_owned(),
            command: val.get("command")?.as_str()?.to_owned(),
            passed: val.get("passed")?.as_bool()?,
            exit_code: i32::try_from(val.get("exit_code")?.as_i64()?).ok()?,
            duration_ms: val.get("duration_ms")?.as_u64()?,
            over_ceiling: val.get("over_ceiling")?.as_bool()?,
            cache_hit: val.get("cache_hit")?.as_bool()?,
            stdout: val
                .get("stdout")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned(),
            stderr: val
                .get("stderr")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonCheckReport {
    pub passed: bool,
    pub total_ms: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub results: Vec<DaemonGateResult>,
    pub ceiling_warnings: Vec<String>,
}

impl DaemonCheckReport {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(true)),
            (
                String::from("event"),
                JsonValue::Str(String::from("check_result")),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("total_ms"), JsonValue::U64(self.total_ms)),
            (String::from("cache_hits"), JsonValue::U64(self.cache_hits)),
            (
                String::from("cache_misses"),
                JsonValue::U64(self.cache_misses),
            ),
            (
                String::from("results"),
                JsonValue::Array(
                    self.results
                        .iter()
                        .map(DaemonGateResult::to_json_value)
                        .collect(),
                ),
            ),
            (
                String::from("ceiling_warnings"),
                JsonValue::Array(
                    self.ceiling_warnings
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
        ])
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        self.to_json_value().to_json()
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Option<Self> {
        let raw_results = val.get("results")?.as_array()?;
        let mut results = Vec::with_capacity(raw_results.len());
        for item in raw_results {
            results.push(DaemonGateResult::from_json_value(item)?);
        }
        let warnings = val
            .get("ceiling_warnings")
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            passed: val.get("passed")?.as_bool()?,
            total_ms: val.get("total_ms")?.as_u64()?,
            cache_hits: val.get("cache_hits")?.as_u64()?,
            cache_misses: val.get("cache_misses")?.as_u64()?,
            results,
            ceiling_warnings: warnings,
        })
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for res in &self.results {
            let status = if res.passed { "PASS" } else { "FAIL" };
            let tag = if res.cache_hit { " [cached]" } else { "" };
            let _ = writeln!(
                out,
                "[{status}] tier {} {} ({}ms){tag}",
                res.tier, res.name, res.duration_ms
            );
            if !res.passed && !res.stderr.trim().is_empty() {
                let _ = writeln!(out, "  {}", res.stderr.trim());
            }
        }
        for warn in &self.ceiling_warnings {
            let _ = writeln!(out, "WARN: {warn}");
        }
        let verdict = if self.passed { "ok" } else { "failed" };
        let _ = writeln!(
            out,
            "ratchet check: {verdict} ({} gates, {}ms, {} cached)",
            self.results.len(),
            self.total_ms,
            self.cache_hits
        );
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: u32,
    pub uptime_ms: u64,
    pub repo: String,
    pub socket: String,
    pub cache_entries: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub hit_rate: f64,
    pub packages: u64,
    pub prewarmed: u64,
    pub prewarm_failures: usize,
    pub gates: Vec<CachedGateSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGateSummary {
    pub name: String,
    pub tier: String,
    pub passed: bool,
    pub duration_ms: u64,
}

impl DaemonStatus {
    #[must_use]
    pub fn to_json(&self) -> String {
        let gate_items: Vec<JsonValue> = self
            .gates
            .iter()
            .map(|g| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(g.name.clone())),
                    (String::from("tier"), JsonValue::Str(g.tier.clone())),
                    (String::from("passed"), JsonValue::Bool(g.passed)),
                    (String::from("duration_ms"), JsonValue::U64(g.duration_ms)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(true)),
            (
                String::from("event"),
                JsonValue::Str(String::from("status")),
            ),
            (String::from("running"), JsonValue::Bool(self.running)),
            (String::from("pid"), JsonValue::U64(u64::from(self.pid))),
            (String::from("uptime_ms"), JsonValue::U64(self.uptime_ms)),
            (String::from("repo"), JsonValue::Str(self.repo.clone())),
            (String::from("socket"), JsonValue::Str(self.socket.clone())),
            (
                String::from("cache_entries"),
                JsonValue::U64(self.cache_entries),
            ),
            (String::from("cache_hits"), JsonValue::U64(self.cache_hits)),
            (
                String::from("cache_misses"),
                JsonValue::U64(self.cache_misses),
            ),
            (
                String::from("hit_rate"),
                JsonValue::Float(format!("{:.4}", self.hit_rate)),
            ),
            (String::from("packages"), JsonValue::U64(self.packages)),
            (String::from("prewarmed"), JsonValue::U64(self.prewarmed)),
            (
                String::from("prewarm_failures"),
                JsonValue::U64(u64::try_from(self.prewarm_failures).unwrap_or(u64::MAX)),
            ),
            (String::from("gates"), JsonValue::Array(gate_items)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Option<Self> {
        let gates = val
            .get("gates")
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|g| {
                        Some(CachedGateSummary {
                            name: g.get("name")?.as_str()?.to_owned(),
                            tier: g.get("tier")?.as_str()?.to_owned(),
                            passed: g.get("passed")?.as_bool()?,
                            duration_ms: g.get("duration_ms")?.as_u64()?,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            running: val.get("running")?.as_bool()?,
            pid: u32::try_from(val.get("pid")?.as_u64()?).ok()?,
            uptime_ms: val.get("uptime_ms")?.as_u64()?,
            repo: val.get("repo")?.as_str()?.to_owned(),
            socket: val.get("socket")?.as_str()?.to_owned(),
            cache_entries: val.get("cache_entries")?.as_u64()?,
            cache_hits: val.get("cache_hits")?.as_u64()?,
            cache_misses: val.get("cache_misses")?.as_u64()?,
            hit_rate: val
                .get("hit_rate")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            packages: val.get("packages")?.as_u64()?,
            prewarmed: val.get("prewarmed")?.as_u64()?,
            prewarm_failures: val
                .get("prewarm_failures")
                .and_then(JsonValue::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0),
            gates,
        })
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let state = if self.running { "running" } else { "stopped" };
        format!(
            "ratchetd: {state} (pid={}, uptime={}ms, packages={}, cache={}, hits={}, misses={}, hit_rate={:.1}%, prewarmed={}, prewarm_failures={})\n",
            self.pid,
            self.uptime_ms,
            self.packages,
            self.cache_entries,
            self.cache_hits,
            self.cache_misses,
            self.hit_rate * 100.0,
            self.prewarmed,
            self.prewarm_failures
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonCheckRequest {
    pub tiers: Vec<String>,
    pub gate: Option<String>,
    pub gates: Vec<String>,
    pub changed: Vec<String>,
    pub stream: bool,
    pub fail_fast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    pub repo_root: PathBuf,
    pub socket_path: PathBuf,
    pub poll_ms: u64,
    pub watch: bool,
}

impl DaemonConfig {
    #[must_use]
    pub fn new(repo_root: PathBuf) -> Self {
        let socket_path = default_socket_path(&repo_root);
        Self {
            repo_root,
            socket_path,
            poll_ms: DEFAULT_POLL_MS,
            watch: true,
        }
    }
}

struct DaemonState {
    repo_root: PathBuf,
    socket_path: PathBuf,
    cache_path: PathBuf,
    started_at: Instant,
    graph: WorkspaceGraph,
    file_cache: FileFingerprintCache,
    disk_cache: DaemonCacheDisk,
}

impl DaemonState {
    fn new(repo_root: PathBuf, socket_path: PathBuf) -> Self {
        let cache_path = cache_path_for_repo(&repo_root);
        let disk_cache = DaemonCacheDisk::load(&cache_path);
        let graph = WorkspaceGraph::discover(&repo_root);
        Self {
            repo_root,
            socket_path,
            cache_path,
            started_at: Instant::now(),
            graph,
            file_cache: FileFingerprintCache::new(),
            disk_cache,
        }
    }

    fn refresh_workspace(&mut self) -> (Vec<String>, String, BTreeMap<String, String>) {
        let files = list_workspace_files(&self.repo_root);
        let live: BTreeSet<String> = files.iter().cloned().collect();
        self.file_cache.prune(&live);
        self.graph = WorkspaceGraph::discover_from_files(&self.repo_root, &files);
        let repo_fp =
            WorkspaceGraph::repo_fingerprint(&self.repo_root, &files, &mut self.file_cache);
        let pkg_fps =
            self.graph
                .package_fingerprints(&self.repo_root, &files, &mut self.file_cache);
        (files, repo_fp, pkg_fps)
    }

    fn status(&self) -> DaemonStatus {
        let uptime_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let gates = self
            .disk_cache
            .entries
            .values()
            .map(|e| CachedGateSummary {
                name: e.gate_name.clone(),
                tier: e.tier.clone(),
                passed: e.passed,
                duration_ms: e.duration_ms,
            })
            .collect();
        let prewarm_failures = self
            .disk_cache
            .entries
            .values()
            .filter(|e| !e.passed)
            .count();
        DaemonStatus {
            running: true,
            pid: std::process::id(),
            uptime_ms,
            repo: self.repo_root.display().to_string(),
            socket: self.socket_path.display().to_string(),
            cache_entries: u64::try_from(self.disk_cache.entries.len()).unwrap_or(u64::MAX),
            cache_hits: self.disk_cache.cache_hits,
            cache_misses: self.disk_cache.cache_misses,
            hit_rate: self.disk_cache.hit_rate(),
            packages: u64::try_from(self.graph.packages.len()).unwrap_or(u64::MAX),
            prewarmed: self.disk_cache.prewarmed,
            prewarm_failures,
            gates,
        }
    }
}

struct DaemonFilesGuard {
    socket_path: PathBuf,
    pid_path: PathBuf,
}

impl Drop for DaemonFilesGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
        let _ = fs::remove_file(&self.pid_path);
    }
}

pub struct DaemonHandle {
    socket_path: PathBuf,
    pid_path: PathBuf,
    running: Arc<AtomicBool>,
    server_thread: Option<JoinHandle<()>>,
}

fn wake_listener(socket_path: &Path) {
    let _ = UnixStream::connect(socket_path);
}

impl DaemonHandle {
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn pid_path(&self) -> &Path {
        &self.pid_path
    }

    fn stop_inner(&mut self) {
        if let Some(handle) = self.server_thread.take() {
            self.running.store(false, Ordering::SeqCst);
            wake_listener(&self.socket_path);
            let _ = handle.join();
        }
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn lock_state(state: &Mutex<DaemonState>) -> std::sync::MutexGuard<'_, DaemonState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn tier_rank(tier: &str) -> u8 {
    match tier {
        "0" => 0,
        "1" => 1,
        "2" => 2,
        _ => 3,
    }
}

pub fn execute_program_streaming(
    program: &str,
    args: &[&str],
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    let start = Instant::now();
    let spawn = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = spawn else {
        return CommandOutput {
            exit_code: 127,
            stdout: String::new(),
            stderr: format!("failed to spawn {program}"),
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
    };
    let (tx, rx) = mpsc::channel::<(&'static str, String)>();
    let out_handle = child.stdout.take().map(|pipe| {
        let tx_out = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx_out.send(("stdout", line));
            }
        })
    });
    let err_handle = child.stderr.take().map(|pipe| {
        let tx_err = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx_err.send(("stderr", line));
            }
        })
    });
    drop(tx);
    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();
    for (stream_name, line) in rx {
        on_chunk(stream_name, &line);
        if stream_name == "stdout" {
            stdout_buf.push_str(&line);
            stdout_buf.push('\n');
        } else {
            stderr_buf.push_str(&line);
            stderr_buf.push('\n');
        }
    }
    let _ = out_handle.map(JoinHandle::join);
    let _ = err_handle.map(JoinHandle::join);
    let exit_code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    CommandOutput {
        exit_code,
        stdout: stdout_buf,
        stderr: stderr_buf,
        duration_ms,
    }
}

pub fn execute_gate_streaming(
    command: &str,
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    execute_program_streaming("bash", &["-euo", "pipefail", "-c", command], cwd, on_chunk)
}

fn write_json_line(stream: &mut UnixStream, line: &str) {
    let _ = writeln!(stream, "{line}");
    let _ = stream.flush();
}

fn error_json(msg: &str) -> String {
    JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(false)),
        (String::from("error"), JsonValue::Str(msg.to_owned())),
    ])
    .to_json()
}

fn extract_string_array(val: Option<&JsonValue>) -> Vec<String> {
    val.and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::cast_precision_loss)]
fn compute_ceiling_warning(
    cfg: &RatchetConfig,
    gate: &GateConfig,
    duration_ms: u64,
) -> (bool, Option<String>) {
    let limit_secs = cfg
        .ceilings
        .per_gate
        .get(&gate.name)
        .copied()
        .or_else(|| gate.timeout_seconds.map(|s| s as f64));
    let over = limit_secs.is_some_and(|secs| (duration_ms as f64) > secs * 1000.0);
    let warn = if over && let Some(secs) = limit_secs {
        Some(format!(
            "gate '{}' took {}ms exceeding ceiling {}s",
            gate.name, duration_ms, secs
        ))
    } else {
        None
    };
    (over, warn)
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn handle_check_cmd(req: &JsonValue, state_arc: &Arc<Mutex<DaemonState>>, stream: &mut UnixStream) {
    let tiers_raw = extract_string_array(req.get("tiers"));
    let tiers = if tiers_raw.is_empty() {
        vec![String::from("0"), String::from("1")]
    } else {
        tiers_raw
    };
    let gate_filter = req
        .get("gate")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let selected_names = extract_string_array(req.get("gates"));
    let fail_fast = req
        .get("fail_fast")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let stream_events = req
        .get("stream")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);

    let (repo_root, cfg, planned): (PathBuf, RatchetConfig, Vec<(GateConfig, String, String)>) = {
        let mut state = lock_state(state_arc);
        let repo_root = state.repo_root.clone();
        let cfg = match RatchetConfig::load(&repo_root.join(CONFIG_FILENAME)) {
            Ok(c) => c,
            Err(err) => {
                write_json_line(stream, &error_json(&err.to_string()));
                return;
            }
        };
        let (files, repo_fp, pkg_fps) = state.refresh_workspace();
        let mut selected: Vec<GateConfig> = cfg
            .gates
            .iter()
            .filter(|g| {
                if gate_filter.is_some() || !selected_names.is_empty() {
                    gate_filter.as_deref() == Some(g.name.as_str())
                        || selected_names.iter().any(|wanted| wanted == &g.name)
                } else {
                    tiers.iter().any(|t| t == &g.tier)
                }
            })
            .cloned()
            .collect();
        selected.sort_by_key(|g| tier_rank(&g.tier));
        let mut plan = Vec::with_capacity(selected.len());
        let graph = state.graph.clone();
        for gate in selected {
            let input_fp = graph.gate_fingerprint(
                &repo_root,
                &files,
                &gate,
                &pkg_fps,
                &repo_fp,
                &mut state.file_cache,
            );
            let cmd_hash = effective_command_hash(&repo_root, &gate.command, &mut state.file_cache);
            plan.push((gate, input_fp, cmd_hash));
        }
        (repo_root, cfg, plan)
    };

    let check_start = Instant::now();
    let mut results = Vec::with_capacity(planned.len());
    let mut ceiling_warnings = Vec::new();
    let mut tier_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mut all_passed = true;

    for (gate, input_fp, cmd_hash) in planned {
        let cached_opt = state_arc.lock().ok().and_then(|mut s| {
            let hit = s.disk_cache.entries.get(&gate.name).and_then(|entry| {
                (entry.input_fingerprint == input_fp && entry.command_hash == cmd_hash)
                    .then(|| entry.clone())
            });
            if hit.is_some() {
                s.disk_cache.cache_hits = s.disk_cache.cache_hits.saturating_add(1);
            } else {
                s.disk_cache.cache_misses = s.disk_cache.cache_misses.saturating_add(1);
            }
            hit
        });

        let gate_res = if let Some(cached) = cached_opt {
            hits = hits.saturating_add(1);
            let (over_ceiling, warn) = compute_ceiling_warning(&cfg, &gate, cached.duration_ms);
            if let Some(w) = warn {
                ceiling_warnings.push(w);
            }
            DaemonGateResult {
                name: gate.name.clone(),
                tier: gate.tier.clone(),
                command: gate.command.clone(),
                passed: cached.passed,
                exit_code: cached.exit_code,
                duration_ms: 0,
                over_ceiling,
                cache_hit: true,
                stdout: cached.stdout,
                stderr: cached.stderr,
            }
        } else {
            misses = misses.saturating_add(1);
            let gate_name_clone = gate.name.clone();
            let out = execute_gate_streaming(&gate.command, &repo_root, &mut |kind, line| {
                if stream_events {
                    let chunk = JsonValue::Object(vec![
                        (String::from("event"), JsonValue::Str(String::from("chunk"))),
                        (
                            String::from("gate"),
                            JsonValue::Str(gate_name_clone.clone()),
                        ),
                        (String::from("stream"), JsonValue::Str(kind.to_owned())),
                        (String::from("line"), JsonValue::Str(line.to_owned())),
                    ])
                    .to_json();
                    write_json_line(stream, &chunk);
                }
            });
            let passed = out.exit_code == 0;
            let (over_ceiling, warn) = compute_ceiling_warning(&cfg, &gate, out.duration_ms);
            if let Some(w) = warn {
                ceiling_warnings.push(w);
            }
            let entry = CachedGateEntry {
                gate_name: gate.name.clone(),
                tier: gate.tier.clone(),
                command: gate.command.clone(),
                command_hash: cmd_hash,
                input_fingerprint: input_fp,
                passed,
                exit_code: out.exit_code,
                duration_ms: out.duration_ms,
                stdout: out.stdout.clone(),
                stderr: out.stderr.clone(),
            };
            {
                let mut s = lock_state(state_arc);
                s.disk_cache.entries.insert(gate.name.clone(), entry);
                s.disk_cache.save(&s.cache_path);
            }
            DaemonGateResult {
                name: gate.name.clone(),
                tier: gate.tier.clone(),
                command: gate.command.clone(),
                passed,
                exit_code: out.exit_code,
                duration_ms: out.duration_ms,
                over_ceiling,
                cache_hit: false,
                stdout: out.stdout,
                stderr: out.stderr,
            }
        };

        if !gate_res.passed {
            all_passed = false;
        }
        emit_gate_run_telemetry(
            &repo_root,
            &cfg.project.name,
            &gate_res.name,
            &gate_res.tier,
            gate_res.passed,
            gate_res.duration_ms,
            gate_res.cache_hit,
        );
        *tier_totals.entry(gate_res.tier.clone()).or_insert(0) += gate_res.duration_ms;
        if stream_events {
            let done_line = JsonValue::Object(vec![
                (
                    String::from("event"),
                    JsonValue::Str(String::from("gate_done")),
                ),
                (String::from("name"), JsonValue::Str(gate_res.name.clone())),
                (String::from("tier"), JsonValue::Str(gate_res.tier.clone())),
                (String::from("passed"), JsonValue::Bool(gate_res.passed)),
                (
                    String::from("cache_hit"),
                    JsonValue::Bool(gate_res.cache_hit),
                ),
                (
                    String::from("duration_ms"),
                    JsonValue::U64(gate_res.duration_ms),
                ),
            ])
            .to_json();
            write_json_line(stream, &done_line);
        }
        let stop_early = !gate_res.passed && fail_fast;
        results.push(gate_res);
        if stop_early {
            break;
        }
    }

    for (tier, ceiling) in [
        ("0", cfg.ceilings.tier0_seconds),
        ("1", cfg.ceilings.tier1_seconds),
        ("2", cfg.ceilings.tier2_seconds),
    ] {
        if let (Some(ms), Some(secs)) = (tier_totals.get(tier), ceiling)
            && (*ms as f64) > secs * 1000.0
        {
            ceiling_warnings.push(format!("tier {tier} took {ms}ms exceeding ceiling {secs}s"));
        }
    }

    {
        let s = lock_state(state_arc);
        s.disk_cache.save(&s.cache_path);
    }

    let report = DaemonCheckReport {
        passed: all_passed,
        total_ms: u64::try_from(check_start.elapsed().as_millis()).unwrap_or(u64::MAX),
        cache_hits: hits,
        cache_misses: misses,
        results,
        ceiling_warnings,
    };
    write_json_line(stream, &report.to_json());
}

fn handle_invalidate_cmd(
    req: &JsonValue,
    state_arc: &Arc<Mutex<DaemonState>>,
    stream: &mut UnixStream,
) {
    let all = req.get("all").and_then(JsonValue::as_bool).unwrap_or(false);
    let paths = extract_string_array(req.get("paths"));
    let mut state = lock_state(state_arc);
    let mut removed = Vec::new();
    if all || paths.is_empty() {
        removed.extend(state.disk_cache.entries.keys().cloned());
        state.disk_cache.entries.clear();
    } else {
        let _ = state.refresh_workspace();
        let affected = RatchetConfig::load(&state.repo_root.join(CONFIG_FILENAME))
            .map(|cfg| state.graph.affected_gates(&cfg, &paths))
            .unwrap_or_default();
        for gate_name in affected {
            if state.disk_cache.entries.remove(&gate_name).is_some() {
                removed.push(gate_name);
            }
        }
    }
    state.disk_cache.save(&state.cache_path);
    let remaining = u64::try_from(state.disk_cache.entries.len()).unwrap_or(u64::MAX);
    let resp = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (
            String::from("event"),
            JsonValue::Str(String::from("invalidated")),
        ),
        (
            String::from("gates"),
            JsonValue::Array(removed.into_iter().map(JsonValue::Str).collect()),
        ),
        (String::from("remaining"), JsonValue::U64(remaining)),
    ])
    .to_json();
    write_json_line(stream, &resp);
}

fn handle_workspace_cmd(
    req: &JsonValue,
    state_arc: &Arc<Mutex<DaemonState>>,
    stream: &mut UnixStream,
) {
    let changed = extract_string_array(req.get("changed"));
    let mut state = lock_state(state_arc);
    let (_files, repo_fp, _pkg_fps) = state.refresh_workspace();
    let affected_packages = state.graph.affected_packages(&changed);
    let affected_gates = RatchetConfig::load(&state.repo_root.join(CONFIG_FILENAME))
        .map(|cfg| state.graph.affected_gates(&cfg, &changed))
        .unwrap_or_default();
    let resp = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (
            String::from("event"),
            JsonValue::Str(String::from("workspace")),
        ),
        (String::from("repo_fingerprint"), JsonValue::Str(repo_fp)),
        (String::from("graph"), state.graph.to_json_value()),
        (
            String::from("affected_packages"),
            JsonValue::Array(affected_packages.into_iter().map(JsonValue::Str).collect()),
        ),
        (
            String::from("affected_gates"),
            JsonValue::Array(affected_gates.into_iter().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    write_json_line(stream, &resp);
}

fn handle_client(
    mut stream: UnixStream,
    state_arc: &Arc<Mutex<DaemonState>>,
    running: &Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut line = String::new();
    let bytes = stream
        .try_clone()
        .ok()
        .and_then(|s| BufReader::new(s).read_line(&mut line).ok())
        .unwrap_or(0);
    if bytes == 0 {
        return;
    }
    let Ok(req) = parse_json(line.trim()) else {
        write_json_line(&mut stream, &error_json("invalid JSON request"));
        return;
    };
    let Some(cmd) = req.get("cmd").and_then(JsonValue::as_str) else {
        write_json_line(&mut stream, &error_json("missing 'cmd' field"));
        return;
    };
    match cmd {
        "ping" => {
            let uptime_ms = state_arc.lock().ok().map_or(0, |s| {
                u64::try_from(s.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
            });
            let resp = JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(true)),
                (String::from("event"), JsonValue::Str(String::from("pong"))),
                (
                    String::from("pid"),
                    JsonValue::U64(u64::from(std::process::id())),
                ),
                (String::from("uptime_ms"), JsonValue::U64(uptime_ms)),
            ])
            .to_json();
            write_json_line(&mut stream, &resp);
        }
        "status" => {
            let status_json = lock_state(state_arc).status().to_json();
            write_json_line(&mut stream, &status_json);
        }
        "workspace" => handle_workspace_cmd(&req, state_arc, &mut stream),
        "invalidate" => handle_invalidate_cmd(&req, state_arc, &mut stream),
        "check" => handle_check_cmd(&req, state_arc, &mut stream),
        "shutdown" => {
            running.store(false, Ordering::SeqCst);
            let resp = JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(true)),
                (
                    String::from("event"),
                    JsonValue::Str(String::from("shutdown")),
                ),
            ])
            .to_json();
            write_json_line(&mut stream, &resp);
        }
        other => {
            write_json_line(
                &mut stream,
                &error_json(&format!("unknown command '{other}'")),
            );
        }
    }
}

type FileSig = (u128, u64);
type TreeSnapshot = (BTreeMap<String, FileSig>, Option<FileSig>);

fn file_mtime_size(path: &Path) -> Option<FileSig> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((mtime_ns, meta.len()))
}

fn snapshot_tree(root: &Path) -> TreeSnapshot {
    let map = list_workspace_files_with_meta(root);
    let git_head = file_mtime_size(&root.join(".git/HEAD"));
    let git_index = file_mtime_size(&root.join(".git/index"));
    let git_sig = match (git_head, git_index) {
        (Some((m1, s1)), Some((m2, s2))) => Some((m1.wrapping_add(m2), s1.wrapping_add(s2))),
        (Some(v), None) | (None, Some(v)) => Some(v),
        (None, None) => None,
    };
    (map, git_sig)
}

fn diff_snapshots(
    prev: &BTreeMap<String, (u128, u64)>,
    curr: &BTreeMap<String, (u128, u64)>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (k, v) in curr {
        if prev.get(k) != Some(v) {
            changed.push(k.clone());
        }
    }
    for k in prev.keys() {
        if !curr.contains_key(k) {
            changed.push(k.clone());
        }
    }
    changed.sort();
    changed
}

fn prewarm_affected_gates(state_arc: &Arc<Mutex<DaemonState>>, changed_paths: &[String]) {
    let (project_name, plan): (String, Vec<(PathBuf, GateConfig, String, String)>) = {
        let mut state = lock_state(state_arc);
        let repo_root = state.repo_root.clone();
        let Ok(cfg) = RatchetConfig::load(&repo_root.join(CONFIG_FILENAME)) else {
            return;
        };
        let (files, repo_fp, pkg_fps) = state.refresh_workspace();
        let affected: BTreeSet<String> = state
            .graph
            .affected_gates(&cfg, changed_paths)
            .into_iter()
            .collect();
        let graph = state.graph.clone();
        let mut to_run = Vec::new();
        for gate in &cfg.gates {
            if gate.tier != "0" {
                if affected.contains(&gate.name) {
                    state.disk_cache.entries.remove(&gate.name);
                }
                continue;
            }
            let input_fp = graph.gate_fingerprint(
                &repo_root,
                &files,
                gate,
                &pkg_fps,
                &repo_fp,
                &mut state.file_cache,
            );
            let cmd_hash = effective_command_hash(&repo_root, &gate.command, &mut state.file_cache);
            let already_valid = state
                .disk_cache
                .entries
                .get(&gate.name)
                .is_some_and(|e| e.input_fingerprint == input_fp && e.command_hash == cmd_hash);
            if !already_valid {
                to_run.push((repo_root.clone(), gate.clone(), input_fp, cmd_hash));
            }
        }
        (cfg.project.name, to_run)
    };

    for (repo_root, gate, input_fp, cmd_hash) in plan {
        let out = execute_gate_streaming(&gate.command, &repo_root, &mut noop_stream);
        let passed = out.exit_code == 0;
        emit_gate_run_telemetry(
            &repo_root,
            &project_name,
            &gate.name,
            &gate.tier,
            passed,
            out.duration_ms,
            false,
        );
        let entry = CachedGateEntry {
            gate_name: gate.name.clone(),
            tier: gate.tier.clone(),
            command: gate.command.clone(),
            command_hash: cmd_hash,
            input_fingerprint: input_fp,
            passed,
            exit_code: out.exit_code,
            duration_ms: out.duration_ms,
            stdout: out.stdout,
            stderr: out.stderr,
        };
        let mut s = lock_state(state_arc);
        s.disk_cache.entries.insert(gate.name.clone(), entry);
        s.disk_cache.prewarmed = s.disk_cache.prewarmed.saturating_add(1);
        s.disk_cache.save(&s.cache_path);
    }
}

fn next_idle_wait_ms(current_wait_ms: u64, base_poll_ms: u64) -> u64 {
    let max_wait = base_poll_ms.saturating_mul(8).max(4_000);
    current_wait_ms.saturating_mul(2).min(max_wait)
}

fn spawn_watcher(
    repo_root: PathBuf,
    poll_ms: u64,
    state_arc: Arc<Mutex<DaemonState>>,
    running: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let (mut prev_files, mut prev_git) = snapshot_tree(&repo_root);
        let step_ms = 100u64;
        let mut wait_ms = poll_ms;
        while running.load(Ordering::SeqCst) {
            let mut slept = 0u64;
            while slept < wait_ms && running.load(Ordering::SeqCst) {
                let chunk = (wait_ms - slept).min(step_ms);
                thread::sleep(Duration::from_millis(chunk));
                slept = slept.saturating_add(chunk);
            }
            if !running.load(Ordering::SeqCst) {
                break;
            }
            let (curr_files, curr_git) = snapshot_tree(&repo_root);
            let changed = diff_snapshots(&prev_files, &curr_files);
            if !changed.is_empty() || curr_git != prev_git {
                prewarm_affected_gates(&state_arc, &changed);
                let (post_files, post_git) = snapshot_tree(&repo_root);
                prev_files = post_files;
                prev_git = post_git;
                wait_ms = poll_ms;
            } else {
                wait_ms = next_idle_wait_ms(wait_ms, poll_ms);
            }
        }
    })
}

fn bind_listener(socket_path: &Path, pid_path: &Path) -> Result<UnixListener, DaemonError> {
    if socket_path.exists() {
        if ping(socket_path).is_ok() {
            return Err(DaemonError::AlreadyRunning(socket_path.to_path_buf()));
        }
        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_file(pid_path);
    }
    let _ = socket_path.parent().map(fs::create_dir_all);
    let listener = UnixListener::bind(socket_path)?;
    fs::write(pid_path, format!("{}\n", std::process::id()))?;
    Ok(listener)
}

fn run_accept_loop(
    listener: &UnixListener,
    config: &DaemonConfig,
    state_arc: &Arc<Mutex<DaemonState>>,
    running: &Arc<AtomicBool>,
) {
    let watcher = if config.watch && config.poll_ms > 0 {
        Some(spawn_watcher(
            config.repo_root.clone(),
            config.poll_ms,
            Arc::clone(state_arc),
            Arc::clone(running),
        ))
    } else {
        None
    };

    for stream in listener.incoming().flatten() {
        if !running.load(Ordering::SeqCst) {
            break;
        }
        handle_client(stream, state_arc, running);
        if !running.load(Ordering::SeqCst) {
            break;
        }
    }

    running.store(false, Ordering::SeqCst);
    if let Some(handle) = watcher {
        let _ = handle.join();
    }
    let state = lock_state(state_arc);
    state.disk_cache.save(&state.cache_path);
}

#[allow(clippy::missing_errors_doc)]
pub fn start_daemon_background(config: DaemonConfig) -> Result<DaemonHandle, DaemonError> {
    let pid_path = pid_path_for_socket(&config.socket_path);
    let listener = bind_listener(&config.socket_path, &pid_path)?;
    let state_arc = Arc::new(Mutex::new(DaemonState::new(
        config.repo_root.clone(),
        config.socket_path.clone(),
    )));
    let running = Arc::new(AtomicBool::new(true));
    let running_thread = Arc::clone(&running);
    let sock_out = config.socket_path.clone();
    let pid_out = pid_path.clone();

    let server_thread = thread::spawn(move || {
        let _guard = DaemonFilesGuard {
            socket_path: config.socket_path.clone(),
            pid_path,
        };
        run_accept_loop(&listener, &config, &state_arc, &running_thread);
    });

    Ok(DaemonHandle {
        socket_path: sock_out,
        pid_path: pid_out,
        running,
        server_thread: Some(server_thread),
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn run_daemon_foreground(config: &DaemonConfig) -> Result<(), DaemonError> {
    let pid_path = pid_path_for_socket(&config.socket_path);
    let listener = bind_listener(&config.socket_path, &pid_path)?;
    let _guard = DaemonFilesGuard {
        socket_path: config.socket_path.clone(),
        pid_path,
    };
    let state_arc = Arc::new(Mutex::new(DaemonState::new(
        config.repo_root.clone(),
        config.socket_path.clone(),
    )));
    let running = Arc::new(AtomicBool::new(true));
    run_accept_loop(&listener, config, &state_arc, &running);
    Ok(())
}

fn noop_stream(_stream: &str, _line: &str) {}

fn protocol_err(msg: &str) -> DaemonError {
    DaemonError::Protocol(String::from(msg))
}

fn send_single_request(socket_path: &Path, request_json: &str) -> Result<JsonValue, DaemonError> {
    let mut stream = UnixStream::connect(socket_path)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    writeln!(stream, "{request_json}")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(parse_json(line.trim())?)
}

#[allow(clippy::missing_errors_doc)]
pub fn ping(socket_path: &Path) -> Result<u32, DaemonError> {
    let resp = send_single_request(socket_path, "{\"cmd\":\"ping\"}")?;
    if resp.get("ok").and_then(JsonValue::as_bool) != Some(true) {
        return Err(protocol_err("ping failed"));
    }
    let Some(pid) = resp
        .get("pid")
        .and_then(JsonValue::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    else {
        return Err(protocol_err("missing pid"));
    };
    Ok(pid)
}

#[allow(clippy::missing_errors_doc)]
pub fn query_status(socket_path: &Path) -> Result<DaemonStatus, DaemonError> {
    let resp = send_single_request(socket_path, "{\"cmd\":\"status\"}")?;
    let Some(st) = DaemonStatus::from_json_value(&resp) else {
        return Err(protocol_err("invalid status payload"));
    };
    Ok(st)
}

#[allow(clippy::missing_errors_doc)]
pub fn send_shutdown(socket_path: &Path) -> Result<(), DaemonError> {
    let resp = send_single_request(socket_path, "{\"cmd\":\"shutdown\"}")?;
    if resp.get("ok").and_then(JsonValue::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(protocol_err("shutdown rejected"))
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn send_invalidate(
    socket_path: &Path,
    paths: &[String],
    all: bool,
) -> Result<Vec<String>, DaemonError> {
    let req = JsonValue::Object(vec![
        (
            String::from("cmd"),
            JsonValue::Str(String::from("invalidate")),
        ),
        (String::from("all"), JsonValue::Bool(all)),
        (
            String::from("paths"),
            JsonValue::Array(paths.iter().cloned().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    let resp = send_single_request(socket_path, &req)?;
    Ok(extract_string_array(resp.get("gates")))
}

#[allow(clippy::missing_errors_doc)]
pub fn query_workspace(socket_path: &Path, changed: &[String]) -> Result<JsonValue, DaemonError> {
    let req = JsonValue::Object(vec![
        (
            String::from("cmd"),
            JsonValue::Str(String::from("workspace")),
        ),
        (
            String::from("changed"),
            JsonValue::Array(changed.iter().cloned().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    send_single_request(socket_path, &req)
}

#[allow(clippy::missing_errors_doc)]
pub fn check_via_daemon(
    socket_path: &Path,
    request: &DaemonCheckRequest,
    on_chunk: &mut dyn FnMut(&str, &str, &str),
) -> Result<DaemonCheckReport, DaemonError> {
    let mut fields = vec![
        (String::from("cmd"), JsonValue::Str(String::from("check"))),
        (
            String::from("tiers"),
            JsonValue::Array(request.tiers.iter().cloned().map(JsonValue::Str).collect()),
        ),
        (
            String::from("changed"),
            JsonValue::Array(
                request
                    .changed
                    .iter()
                    .cloned()
                    .map(JsonValue::Str)
                    .collect(),
            ),
        ),
        (String::from("stream"), JsonValue::Bool(request.stream)),
        (
            String::from("fail_fast"),
            JsonValue::Bool(request.fail_fast),
        ),
    ];
    if let Some(ref gate) = request.gate {
        fields.push((String::from("gate"), JsonValue::Str(gate.clone())));
    }
    if !request.gates.is_empty() {
        fields.push((
            String::from("gates"),
            JsonValue::Array(request.gates.iter().cloned().map(JsonValue::Str).collect()),
        ));
    }
    let req_json = JsonValue::Object(fields).to_json();
    let mut stream = UnixStream::connect(socket_path)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    writeln!(stream, "{req_json}")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            return Err(protocol_err("daemon closed stream before check_result"));
        }
        let msg = parse_json(line.trim())?;
        if msg.get("ok").and_then(JsonValue::as_bool) == Some(false) {
            let err = msg
                .get("error")
                .and_then(JsonValue::as_str)
                .unwrap_or("daemon check error");
            return Err(protocol_err(err));
        }
        match msg.get("event").and_then(JsonValue::as_str) {
            Some("chunk") => {
                let gate = msg.get("gate").and_then(JsonValue::as_str).unwrap_or("");
                let kind = msg
                    .get("stream")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("stdout");
                let text = msg.get("line").and_then(JsonValue::as_str).unwrap_or("");
                on_chunk(gate, kind, text);
            }
            Some("check_result") => {
                let Some(report) = DaemonCheckReport::from_json_value(&msg) else {
                    return Err(protocol_err("malformed check_result payload"));
                };
                return Ok(report);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use super::{
        DaemonCacheDisk, DaemonCheckRequest, DaemonConfig, DaemonError, DaemonState, DaemonStatus,
        cache_path_for_repo, check_via_daemon, default_socket_path, diff_snapshots,
        execute_gate_streaming, execute_program_streaming, pid_path_for_socket, ping,
        prewarm_affected_gates, query_status, query_workspace, resolve_socket_path,
        run_daemon_foreground, send_invalidate, send_shutdown, send_single_request, snapshot_tree,
        start_daemon_background, tier_rank,
    };

    fn noop_chunk(_gate: &str, _stream: &str, _line: &str) {}

    fn noop_out(_stream: &str, _line: &str) {}

    fn temp_repo(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-daemon-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        let _ = full.parent().map(fs::create_dir_all);
        let _ = fs::write(full, content);
    }

    fn sample_workspace_config() -> &'static str {
        r#"
[project]
name = "daemon-demo"
schema_version = 1

[ceilings]
tier0_seconds = 10
tier1_seconds = 10

[[gate]]
name = "gate-a"
tier = "0"
command = "echo stream-a; echo err-a >&2"
paths = ["crates/a/**"]

[[gate]]
name = "gate-b"
tier = "1"
command = "echo stream-b"
paths = ["crates/b/**"]

[[gate]]
name = "gate-c"
tier = "1"
command = "echo stream-c"
paths = ["crates/c/**"]
"#
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn daemon_warm_check_streaming_selective_invalidation_and_clean_shutdown()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("e2e");
        write_file(
            &dir,
            "crates/a/Cargo.toml",
            "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "crates/a/src/lib.rs", "pub const A: u32 = 1;\n");
        write_file(
            &dir,
            "crates/b/Cargo.toml",
            "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "crates/b/src/lib.rs", "pub const B: u32 = 1;\n");
        write_file(
            &dir,
            "crates/c/Cargo.toml",
            "[package]\nname = \"pkg-c\"\nversion = \"0.1.0\"\n[dependencies]\npkg-b = { path = \"../b\" }\n",
        );
        write_file(&dir, "crates/c/src/lib.rs", "pub const C: u32 = 1;\n");
        write_file(&dir, "ratchet.toml", sample_workspace_config());

        let sock = dir.join(".ratchet/ratchetd.sock");
        let pid = pid_path_for_socket(&sock);
        write_file(&dir, ".ratchet/ratchetd.sock", "stale");
        write_file(&dir, ".ratchet/ratchetd.pid", "999999");

        let config = DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        };
        let handle = start_daemon_background(config.clone())?;
        assert_eq!(handle.socket_path(), sock.as_path());
        assert_eq!(handle.pid_path(), pid.as_path());
        assert!(sock.exists());
        assert!(pid.exists());
        assert!(matches!(
            start_daemon_background(config),
            Err(DaemonError::AlreadyRunning(_))
        ));

        let daemon_pid = ping(&sock)?;
        assert_eq!(daemon_pid, std::process::id());

        let mut chunks: Vec<(String, String, String)> = Vec::new();
        let req = DaemonCheckRequest {
            tiers: vec![String::from("0"), String::from("1")],
            stream: true,
            ..DaemonCheckRequest::default()
        };
        let mut on_chunk = |g: &str, s: &str, l: &str| {
            chunks.push((g.to_owned(), s.to_owned(), l.to_owned()));
        };
        let cold = check_via_daemon(&sock, &req, &mut on_chunk)?;
        assert!(cold.passed);
        assert_eq!(cold.cache_hits, 0);
        assert_eq!(cold.cache_misses, 3);
        assert!(
            chunks
                .iter()
                .any(|(g, s, l)| g == "gate-a" && s == "stdout" && l == "stream-a")
        );
        assert!(
            chunks
                .iter()
                .any(|(g, s, l)| g == "gate-a" && s == "stderr" && l == "err-a")
        );
        assert!(cold.format_text().contains("[PASS] tier 0 gate-a"));

        let warm_start = Instant::now();
        let warm = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        let warm_ms = warm_start.elapsed().as_millis();
        assert!(warm.passed);
        assert_eq!(warm.cache_hits, 3);
        assert_eq!(warm.cache_misses, 0);
        assert!(warm_ms < 100);
        assert!(warm.format_text().contains("[cached]"));

        write_file(&dir, "crates/b/src/lib.rs", "pub const B: u32 = 2;\n");
        let inc = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        assert!(inc.passed);
        assert_eq!(inc.cache_hits, 1);
        assert_eq!(inc.cache_misses, 2);
        let res_a = inc.results.iter().find(|r| r.name == "gate-a");
        let res_b = inc.results.iter().find(|r| r.name == "gate-b");
        let res_c = inc.results.iter().find(|r| r.name == "gate-c");
        assert_eq!(res_a.map(|r| r.cache_hit), Some(true));
        assert_eq!(res_b.map(|r| r.cache_hit), Some(false));
        assert_eq!(res_c.map(|r| r.cache_hit), Some(false));

        let st = query_status(&sock)?;
        assert!(st.running);
        assert_eq!(st.packages, 3);
        assert_eq!(st.cache_entries, 3);
        assert!(st.format_text().contains("ratchetd: running"));

        let ws = query_workspace(&sock, &[String::from("crates/b/src/lib.rs")])?;
        assert!(ws.to_json().contains("\"pkg-c\""));

        let inv = send_invalidate(&sock, &[String::from("crates/a/src/lib.rs")], false)?;
        assert_eq!(inv, vec![String::from("gate-a")]);
        let inv_again = send_invalidate(&sock, &[String::from("crates/a/src/lib.rs")], false)?;
        assert_eq!(inv_again.len(), 0);
        let inv_all = send_invalidate(&sock, &[], true)?;
        assert_eq!(inv_all.len(), 2);

        let single_gate_req = DaemonCheckRequest {
            gate: Some(String::from("gate-a")),
            ..DaemonCheckRequest::default()
        };
        let single = check_via_daemon(&sock, &single_gate_req, &mut noop_chunk)?;
        assert_eq!(single.results.len(), 1);
        assert_eq!(single.results[0].name, "gate-a");

        handle.stop();
        assert!(!sock.exists());
        assert!(!pid.exists());
        assert!(cache_path_for_repo(&dir).exists());

        let reloaded = DaemonCacheDisk::load(&cache_path_for_repo(&dir));
        assert_eq!(reloaded.entries.len(), 1);
        assert!(reloaded.hit_rate() > 0.0);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn watcher_prewarms_on_edit_and_handles_errors_ceilings_and_foreground()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("watch");
        let (_, no_git) = snapshot_tree(&dir);
        assert!(no_git.is_none());
        write_file(&dir, ".git/HEAD", "ref: refs/heads/main\n");
        let (_, head_only) = snapshot_tree(&dir);
        assert!(head_only.is_some());
        write_file(&dir, ".git/index", "idx");
        write_file(&dir, "src/lib.rs", "pub const X: u32 = 1;\n");
        write_file(
            &dir,
            "ratchet.toml",
            r#"
[project]
name = "watch-demo"
schema_version = 1

[ceilings]
tier0_seconds = 0.0001

[[gate]]
name = "fail-gate"
tier = "0"
command = "sleep 0.02; echo oops >&2; exit 1"
timeout_seconds = 0

[[gate]]
name = "tier1-gate"
tier = "1"
command = "echo tier1"

[[gate]]
name = "deep-gate"
tier = "2"
command = "echo deep"
"#,
        );

        let sock = dir.join(".ratchet/watch.sock");
        let cfg = DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 40,
            watch: true,
        };
        let handle = start_daemon_background(cfg)?;
        thread::sleep(Duration::from_millis(60));
        write_file(&dir, "src/lib.rs", "pub const X: u32 = 2;\n");
        let mut prewarmed = false;
        for _ in 0..30 {
            if let Ok(st) = query_status(&sock)
                && st.prewarmed > 0
            {
                prewarmed = true;
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        assert!(prewarmed);

        let req = DaemonCheckRequest {
            tiers: vec![String::from("0")],
            stream: true,
            ..DaemonCheckRequest::default()
        };
        let rep = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        assert!(!rep.passed);
        assert_eq!(rep.cache_hits, 1);
        assert_eq!(rep.ceiling_warnings.len(), 1);
        assert!(rep.format_text().contains("WARN:"));
        assert!(rep.format_text().contains("oops"));

        let _ = send_invalidate(&sock, &[], true);
        let rep_miss = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        assert!(!rep_miss.passed);
        assert_eq!(rep_miss.cache_misses, 1);
        assert_eq!(rep_miss.ceiling_warnings.len(), 2);

        let bad_json = send_single_request(&sock, "{broken")?;
        assert_eq!(
            bad_json.get("ok").and_then(crate::json::JsonValue::as_bool),
            Some(false)
        );
        let missing_cmd = send_single_request(&sock, "{}")?;
        assert_eq!(
            missing_cmd
                .get("ok")
                .and_then(crate::json::JsonValue::as_bool),
            Some(false)
        );
        let unknown_cmd = send_single_request(&sock, "{\"cmd\":\"nope\"}")?;
        assert_eq!(
            unknown_cmd
                .get("ok")
                .and_then(crate::json::JsonValue::as_bool),
            Some(false)
        );
        let _ = UnixStream::connect(&sock);

        let prewarm_state = Arc::new(Mutex::new(DaemonState::new(dir.clone(), sock.clone())));
        prewarm_affected_gates(&prewarm_state, &[]);
        prewarm_affected_gates(&prewarm_state, &[]);

        let _ = fs::remove_file(dir.join("ratchet.toml"));
        assert!(check_via_daemon(&sock, &req, &mut noop_chunk).is_err());

        drop(handle);
        assert!(!sock.exists());

        let fg_sock = dir.join(".ratchet/fg.sock");
        let fg_cfg = DaemonConfig {
            repo_root: dir.clone(),
            socket_path: fg_sock.clone(),
            poll_ms: 0,
            watch: false,
        };
        let fg_sock_client = fg_sock.clone();
        let fg_thread = thread::spawn(move || run_daemon_foreground(&fg_cfg));
        for _ in 0..50 {
            if ping(&fg_sock_client).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        send_shutdown(&fg_sock)?;
        assert!(fg_thread.join().is_ok());
        assert!(!fg_sock.exists());

        let empty_cache = DaemonCacheDisk::load(&dir.join("missing.json"));
        assert!((empty_cache.hit_rate() - 0.0).abs() < f64::EPSILON);
        write_file(&dir, "bad.json", "{bad");
        assert_eq!(
            DaemonCacheDisk::load(&dir.join("bad.json")).entries.len(),
            0
        );
        write_file(&dir, "bad_entries.json", "{\"entries\":[123]}");
        assert_eq!(
            DaemonCacheDisk::load(&dir.join("bad_entries.json"))
                .entries
                .len(),
            0
        );
        assert!(
            DaemonError::Io(String::from("x"))
                .to_string()
                .contains("I/O")
        );
        assert!(
            DaemonError::Protocol(String::from("y"))
                .to_string()
                .contains("protocol")
        );
        assert!(
            DaemonError::AlreadyRunning(dir.clone())
                .to_string()
                .contains("already running")
        );
        assert!(default_socket_path(&dir).ends_with("ratchetd.sock"));
        assert_eq!(
            resolve_socket_path(&dir, Some(" /tmp/custom.sock ")),
            PathBuf::from("/tmp/custom.sock")
        );
        assert!(resolve_socket_path(&dir, Some("  ")).ends_with("ratchetd.sock"));
        assert_eq!(DaemonConfig::new(dir.clone()).poll_ms, 500);
        assert_eq!(tier_rank("2"), 2);
        assert_eq!(tier_rank("off-ci"), 3);

        let stopped = DaemonStatus {
            running: false,
            pid: 0,
            uptime_ms: 0,
            repo: dir.display().to_string(),
            socket: fg_sock.display().to_string(),
            cache_entries: 0,
            cache_hits: 0,
            cache_misses: 0,
            hit_rate: 0.0,
            packages: 0,
            prewarmed: 0,
            prewarm_failures: 0,
            gates: Vec::new(),
        };
        assert!(stopped.format_text().contains("stopped"));

        let out = execute_gate_streaming("echo hi", &dir, &mut noop_out);
        assert_eq!(out.exit_code, 0);
        let bad_prog =
            execute_program_streaming("ratchet-nonexistent-bin-xyz", &[], &dir, &mut noop_out);
        assert_eq!(bad_prog.exit_code, 127);

        let mut prev_map = BTreeMap::new();
        prev_map.insert(String::from("deleted.rs"), (1u128, 2u64));
        let curr_map = BTreeMap::new();
        assert_eq!(
            diff_snapshots(&prev_map, &curr_map),
            vec![String::from("deleted.rs")]
        );

        let missing_cfg_state =
            Arc::new(Mutex::new(DaemonState::new(dir.clone(), fg_sock.clone())));
        prewarm_affected_gates(&missing_cfg_state, &[]);

        let mock_sock = dir.join(".ratchet/mock.sock");
        let mock_listener = UnixListener::bind(&mock_sock)?;
        let mock_thread = thread::spawn(move || {
            let responses = [
                "{\"ok\":false}\n",
                "{\"ok\":true}\n",
                "{\"ok\":false}\n",
                "{\"ok\":false}\n",
                "",
                "{\"ok\":true,\"event\":\"check_result\"}\n",
                "not-json\n",
            ];
            for (response, mut s) in responses
                .into_iter()
                .zip(mock_listener.incoming().flatten())
            {
                let _ = s.try_clone().map(|cloned| {
                    let mut req_line = String::new();
                    let _ = BufReader::new(cloned).read_line(&mut req_line);
                });
                let _ = s.write_all(response.as_bytes());
                let _ = s.flush();
            }
        });
        assert!(ping(&mock_sock).is_err());
        assert!(ping(&mock_sock).is_err());
        assert!(query_status(&mock_sock).is_err());
        assert!(send_shutdown(&mock_sock).is_err());
        assert!(check_via_daemon(&mock_sock, &req, &mut noop_chunk).is_err());
        assert!(check_via_daemon(&mock_sock, &req, &mut noop_chunk).is_err());
        assert!(ping(&mock_sock).is_err());
        let _ = mock_thread.join();

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn watcher_ignores_caches_never_prewarms_tier1_or_tier2_and_caches_failing_tier0_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("prewarm-bounds");
        write_file(&dir, "src/lib.rs", "pub const V: u32 = 1;\n");
        let counter_file = dir.join(".ratchet/fail-runs.count");
        let tier1_marker = dir.join(".ratchet/tier1-ran");
        let tier2_marker = dir.join(".ratchet/tier2-ran");
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                r#"
[project]
name = "prewarm-bounds"
schema_version = 1

[[gate]]
name = "t0-fail"
tier = "0"
command = "echo run >> '{}' && exit 1"

[[gate]]
name = "t0-pass"
tier = "0"
command = "echo ok"

[[gate]]
name = "t1-heavy"
tier = "1"
command = "echo ran > '{}'"

[[gate]]
name = "t2-deep"
tier = "2"
command = "echo ran > '{}'"
"#,
                counter_file.display(),
                tier1_marker.display(),
                tier2_marker.display()
            ),
        );

        let (snap_before, _) = snapshot_tree(&dir);
        write_file(&dir, ".ratchet/daemon-cache.json", "{\"entries\":[]}\n");
        write_file(&dir, ".ruff_cache/0.1/abc", "cache-data");
        write_file(&dir, "quality/snapshots/ruff.toml", "snap");
        write_file(&dir, "tsconfig.tsbuildinfo", "{}");
        let (snap_after, _) = snapshot_tree(&dir);
        assert_eq!(
            diff_snapshots(&snap_before, &snap_after),
            Vec::<String>::new()
        );

        let sock = dir.join(".ratchet/bounds.sock");
        let state_arc = Arc::new(Mutex::new(DaemonState::new(dir.clone(), sock.clone())));
        prewarm_affected_gates(&state_arc, &[String::from("src/lib.rs")]);
        assert!(!tier1_marker.exists());
        assert!(!tier2_marker.exists());
        let first_runs = fs::read_to_string(&counter_file)?.lines().count();
        assert_eq!(first_runs, 1);

        prewarm_affected_gates(&state_arc, &[String::from("src/lib.rs")]);
        prewarm_affected_gates(&state_arc, &[]);
        let second_runs = fs::read_to_string(&counter_file)?.lines().count();
        assert_eq!(second_runs, 1);
        assert!(!tier1_marker.exists());
        assert!(!tier2_marker.exists());

        write_file(&dir, "src/lib.rs", "pub const V: u32 = 2;\n");
        prewarm_affected_gates(&state_arc, &[String::from("src/lib.rs")]);
        let third_runs = fs::read_to_string(&counter_file)?.lines().count();
        assert_eq!(third_runs, 2);

        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;
        let subset_req = DaemonCheckRequest {
            gates: vec![String::from("t0-fail"), String::from("t0-pass")],
            fail_fast: true,
            ..DaemonCheckRequest::default()
        };
        let ff_res = check_via_daemon(&sock, &subset_req, &mut noop_chunk)?;
        assert!(!ff_res.passed);
        assert_eq!(ff_res.results.len(), 1);
        assert_eq!(ff_res.results[0].name, "t0-fail");
        assert!(ff_res.results[0].cache_hit);

        let pass_req = DaemonCheckRequest {
            gates: vec![String::from("t0-pass")],
            ..DaemonCheckRequest::default()
        };
        let p1 = check_via_daemon(&sock, &pass_req, &mut noop_chunk)?;
        assert!(p1.passed);
        let p2 = check_via_daemon(&sock, &pass_req, &mut noop_chunk)?;
        assert!(p2.passed);
        assert_eq!(p2.cache_hits, 1);

        let events = crate::telemetry::ingest_repo_local(&dir, "prewarm-bounds");
        let stats = crate::telemetry::compute_stats(
            &events,
            Some("prewarm-bounds"),
            None,
            crate::telemetry::now_epoch_secs(),
        );
        assert!(stats.cache_hit_ratio.is_some());
        assert!(stats.mean_time_to_green_s.is_some());

        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn editing_justfile_invalidates_cached_just_gate_and_path_scoped_fingerprint()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("justfile-invalidation");
        let bin_dir = dir.join("fake-bin");
        fs::create_dir_all(&bin_dir)?;
        let fake_just = bin_dir.join("just");
        fs::write(&fake_just, "#!/bin/sh\ncat justfile\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake_just, fs::Permissions::from_mode(0o755))?;
        }
        write_file(&dir, "src/lib.rs", "pub fn x() {}\n");
        write_file(&dir, "justfile", "v1\n");
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"just-demo\"\nschema_version = 1\n\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"{}/just lint\"\npaths = [\"src/**\"]\n",
                bin_dir.display()
            ),
        );

        let sock = dir.join(".ratchet/just.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;

        let req = DaemonCheckRequest {
            tiers: vec![String::from("0")],
            ..DaemonCheckRequest::default()
        };
        let first = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        assert!(first.passed);
        assert_eq!(first.cache_misses, 1);
        assert!(first.results[0].stdout.contains("v1"));

        let warm = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        assert_eq!(warm.cache_hits, 1);

        thread::sleep(Duration::from_millis(15));
        write_file(&dir, "justfile", "v2-updated\n");

        let after_edit = check_via_daemon(&sock, &req, &mut noop_chunk)?;
        assert!(after_edit.passed);
        assert_eq!(after_edit.cache_hits, 0);
        assert_eq!(after_edit.cache_misses, 1);
        assert!(after_edit.results[0].stdout.contains("v2-updated"));

        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn watcher_prewarm_touching_repo_does_not_self_trigger_and_emits_telemetry()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("no-self-trigger");
        let runs_log = dir.join(".ratchet/runs.log");
        write_file(&dir, ".git/HEAD", "ref: refs/heads/main\n");
        write_file(&dir, ".git/index", "idx-0");
        write_file(&dir, "src/lib.rs", "pub const N: u32 = 1;\n");
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"no-loop\"\nschema_version = 1\n\n[[gate]]\nname = \"touching-gate\"\ntier = \"0\"\ncommand = \"echo run >> '{}' && echo touch >> state.txt && echo touch >> .git/index && exit 1\"\n",
                runs_log.display()
            ),
        );

        let sock = dir.join(".ratchet/loop.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 25,
            watch: true,
        })?;

        let _ = query_status(&sock);
        thread::sleep(Duration::from_millis(120));
        write_file(&dir, "src/lib.rs", "pub const N: u32 = 2;\n");

        let mut saw_prewarm = false;
        for _ in 0..150 {
            if let Ok(st) = query_status(&sock)
                && st.prewarmed > 0
            {
                saw_prewarm = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_prewarm);

        thread::sleep(Duration::from_millis(200));
        let run_count = fs::read_to_string(&runs_log)?.lines().count();
        assert_eq!(run_count, 1);

        let events = crate::telemetry::ingest_repo_local(&dir, "no-loop");
        assert!(
            events.iter().any(|ev| matches!(
                &ev.payload,
                crate::telemetry::TelemetryPayload::GateRun { gate, status, .. }
                    if gate == "touching-gate" && status == "fail"
            )),
            "expected prewarm failure telemetry to be recorded"
        );

        let st = query_status(&sock)?;
        assert_eq!(st.prewarm_failures, 1);
        assert!(st.to_json().contains("\"prewarm_failures\":1"));
        assert!(st.format_text().contains("prewarm_failures=1"));

        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn blocking_accept_wakes_cleanly_on_stop_and_shutdown_and_backoff_caps()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("blocking-wake");
        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"wake\"\nschema_version = 1\n\n[[gate]]\nname = \"g\"\ntier = \"0\"\ncommand = \"echo ok\"\n",
        );
        let sock = dir.join(".ratchet/wake.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;
        assert_eq!(ping(&sock)?, std::process::id());
        let stop_start = Instant::now();
        handle.stop();
        assert!(stop_start.elapsed() < Duration::from_secs(2));
        assert!(!sock.exists());

        let handle2 = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;
        assert_eq!(ping(&sock)?, std::process::id());
        send_shutdown(&sock)?;
        let rpc_shutdown_start = Instant::now();
        handle2.stop();
        assert!(rpc_shutdown_start.elapsed() < Duration::from_secs(2));
        assert!(!sock.exists());

        assert_eq!(super::command_hash("echo ok").len(), 64);
        assert_eq!(super::next_idle_wait_ms(500, 500), 1_000);
        assert_eq!(super::next_idle_wait_ms(2_000, 500), 4_000);
        assert_eq!(super::next_idle_wait_ms(4_000, 500), 4_000);
        assert_eq!(super::next_idle_wait_ms(5_000, 1_000), 8_000);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
