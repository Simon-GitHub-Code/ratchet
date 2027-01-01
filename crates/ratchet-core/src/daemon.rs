use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig};
use crate::crypto::{encode_hex, sha256};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandOutput;
use crate::telemetry::emit_gate_run_telemetry;
use crate::workspace::{
    FileFingerprintCache, WorkspaceGraph, effective_command_hash, git_state_fingerprint,
    is_git_state_gate, list_workspace_files, list_workspace_files_with_meta,
    resolve_git_common_dir, resolve_local_or_path_tool, resolve_node_tool_binary,
};

pub const DAEMON_SOCK_ENV: &str = "RATCHET_DAEMON_SOCK";
pub const DAEMON_AUTO_ENV: &str = "RATCHET_DAEMON";
pub const DEFAULT_SOCKET_REL: &str = ".ratchet/ratchetd.sock";
pub const DEFAULT_CACHE_REL: &str = ".ratchet/ratchet-daemon-cache.json";
pub const COMMON_CACHE_FILENAME: &str = "ratchet-daemon-cache.json";
pub const DEFAULT_POLL_MS: u64 = 500;
const MAX_HISTORY_ENTRIES: usize = 256;
static CACHE_SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
static CACHE_LOCK_SEQ: AtomicU64 = AtomicU64::new(0);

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
    resolve_git_common_dir(repo_root).map_or_else(
        || repo_root.join(DEFAULT_CACHE_REL),
        |common| common.join(COMMON_CACHE_FILENAME),
    )
}

#[must_use]
pub fn command_hash(command: &str) -> String {
    encode_hex(&sha256(command.as_bytes()))
}

fn ratchet_binary_identity_with(
    version: &str,
    env_bin: Option<&str>,
    current_exe: Option<PathBuf>,
) -> String {
    let resolved = env_bin
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(current_exe);
    let stamp = resolved.as_deref().map_or_else(
        || String::from("unknown"),
        |path| {
            let meta = fs::metadata(path).ok();
            let size = meta.as_ref().map_or(0, fs::Metadata::len);
            let mtime_ns = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}:{size}:{mtime_ns}", path.display())
        },
    );
    format!("v={version};bin={stamp}")
}

fn daemon_command_cache_key_with(
    repo_root: &Path,
    command: &str,
    file_cache: &mut FileFingerprintCache,
    version: &str,
    env_bin: Option<&str>,
    current_exe: Option<PathBuf>,
) -> String {
    let base = effective_command_hash(repo_root, command, file_cache);
    let identity = ratchet_binary_identity_with(version, env_bin, current_exe);
    encode_hex(&sha256(format!("{base}\0{identity}").as_bytes()))
}

fn daemon_command_cache_key(
    repo_root: &Path,
    command: &str,
    file_cache: &mut FileFingerprintCache,
) -> String {
    daemon_command_cache_key_with(
        repo_root,
        command,
        file_cache,
        env!("CARGO_PKG_VERSION"),
        std::env::var("RATCHET_BIN").ok().as_deref(),
        std::env::current_exe().ok(),
    )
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

fn history_key(gate_name: &str, input_fp: &str, cmd_hash: &str) -> String {
    format!("{gate_name}\0{input_fp}\0{cmd_hash}")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonCacheDisk {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub prewarmed: u64,
    pub entries: BTreeMap<String, CachedGateEntry>,
    history: BTreeMap<String, CachedGateEntry>,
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
        let mut history = BTreeMap::new();
        for item in val
            .get("entries")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(entry) = CachedGateEntry::from_json_value(item) {
                let hkey = history_key(
                    &entry.gate_name,
                    &entry.input_fingerprint,
                    &entry.command_hash,
                );
                history.insert(hkey, entry.clone());
                entries.insert(entry.gate_name.clone(), entry);
            }
        }
        for entry in val
            .get("history")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .filter_map(CachedGateEntry::from_json_value)
        {
            let hkey = history_key(
                &entry.gate_name,
                &entry.input_fingerprint,
                &entry.command_hash,
            );
            history.insert(hkey, entry);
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
            history,
        }
    }

    pub fn record_entry(&mut self, entry: CachedGateEntry) {
        let hkey = history_key(
            &entry.gate_name,
            &entry.input_fingerprint,
            &entry.command_hash,
        );
        if self.history.len() >= MAX_HISTORY_ENTRIES
            && !self.history.contains_key(&hkey)
            && let Some(first_key) = self.history.keys().next().cloned()
        {
            self.history.remove(&first_key);
        }
        self.history.insert(hkey, entry.clone());
        self.entries.insert(entry.gate_name.clone(), entry);
    }

    #[must_use]
    pub fn lookup(
        &self,
        gate_name: &str,
        input_fp: &str,
        cmd_hash: &str,
    ) -> Option<CachedGateEntry> {
        if let Some(entry) = self.entries.get(gate_name)
            && entry.input_fingerprint == input_fp
            && entry.command_hash == cmd_hash
        {
            return Some(entry.clone());
        }
        self.history
            .get(&history_key(gate_name, input_fp, cmd_hash))
            .cloned()
    }

    pub fn remove_gate(&mut self, gate_name: &str) -> bool {
        let removed_top = self.entries.remove(gate_name).is_some();
        let prefix = format!("{gate_name}\0");
        let before = self.history.len();
        self.history.retain(|k, _| !k.starts_with(&prefix));
        removed_top || self.history.len() != before
    }

    pub fn clear_all(&mut self) -> Vec<String> {
        let mut names: BTreeSet<String> = self.entries.keys().cloned().collect();
        for entry in self.history.values() {
            names.insert(entry.gate_name.clone());
        }
        self.entries.clear();
        self.history.clear();
        names.into_iter().collect()
    }

    pub fn merge_from(&mut self, other: Self) {
        for (k, v) in other.history {
            self.history.entry(k).or_insert(v);
        }
        for (k, v) in other.entries {
            self.entries.entry(k).or_insert(v);
        }
    }

    pub fn save(&self, path: &Path) {
        let _ = path.parent().map(fs::create_dir_all);
        let items: Vec<JsonValue> = self
            .entries
            .values()
            .map(CachedGateEntry::to_json_value)
            .collect();
        let hist_items: Vec<JsonValue> = self
            .history
            .values()
            .take(MAX_HISTORY_ENTRIES)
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
            (String::from("history"), JsonValue::Array(hist_items)),
        ])
        .to_json();
        let seq = CACHE_SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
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
    last_cache_sig: Option<FileSig>,
}

impl DaemonState {
    fn new(repo_root: PathBuf, socket_path: PathBuf) -> Self {
        let cache_path = cache_path_for_repo(&repo_root);
        let last_cache_sig = file_mtime_size(&cache_path);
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
            last_cache_sig,
        }
    }

    fn sync_disk_cache(&mut self) {
        let curr_sig = file_mtime_size(&self.cache_path);
        if curr_sig.is_some() && curr_sig != self.last_cache_sig {
            let on_disk = DaemonCacheDisk::load(&self.cache_path);
            self.disk_cache.merge_from(on_disk);
            self.last_cache_sig = curr_sig;
        }
    }

    fn persist_disk_cache_inner(&mut self, merge_on_disk: bool) {
        let _lock = CacheDiskLock::acquire(&self.cache_path);
        if merge_on_disk {
            let on_disk = DaemonCacheDisk::load(&self.cache_path);
            self.disk_cache.merge_from(on_disk);
        }
        self.disk_cache.save(&self.cache_path);
        self.last_cache_sig = file_mtime_size(&self.cache_path);
    }

    fn persist_disk_cache(&mut self) {
        self.persist_disk_cache_inner(true);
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

struct CacheDiskLock {
    lock_path: PathBuf,
    owner: String,
}

fn is_stale_cache_lock(lock_path: &Path) -> bool {
    if crate::fleet::pid_file_is_alive(lock_path) {
        return false;
    }
    if let Ok(meta) = fs::metadata(lock_path)
        && meta.len() == 0
        && meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(5))
    {
        return false;
    }
    true
}

impl CacheDiskLock {
    fn acquire(cache_path: &Path) -> Option<Self> {
        Self::acquire_with_attempts(cache_path, 40)
    }

    fn acquire_with_attempts(cache_path: &Path, max_attempts: usize) -> Option<Self> {
        let _ = cache_path.parent().map(fs::create_dir_all);
        let lock_path = cache_path.with_extension("lock");
        let seq = CACHE_LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        let owner = format!("{} {seq}\n", std::process::id());
        let tmp = cache_path.with_extension(format!("lock.tmp.{}.{seq}", std::process::id()));
        if fs::write(&tmp, &owner).is_err() {
            return None;
        }
        let mut acquired = false;
        for attempt in 0..max_attempts {
            if fs::hard_link(&tmp, &lock_path).is_ok() {
                acquired = true;
                break;
            }
            if is_stale_cache_lock(&lock_path) {
                let _ = fs::remove_file(&lock_path);
                continue;
            }
            if attempt + 1 < max_attempts {
                thread::sleep(Duration::from_millis(5));
            }
        }
        let _ = fs::remove_file(&tmp);
        acquired.then_some(Self { lock_path, owner })
    }
}

impl Drop for CacheDiskLock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.lock_path).ok().as_deref() == Some(self.owner.as_str()) {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DirtyCommandPlan {
    Full,
    Direct {
        bin: PathBuf,
        args: Vec<String>,
        narrowed: bool,
    },
    StagedGitleaks {
        bin: PathBuf,
        prefix_args: Vec<String>,
        use_source_flag: bool,
        files: Vec<String>,
    },
}

impl DirtyCommandPlan {
    const fn is_narrowed(&self) -> bool {
        match self {
            Self::Full => false,
            Self::Direct { narrowed, .. } => *narrowed,
            Self::StagedGitleaks { .. } => true,
        }
    }
}

struct StagedDirtyDir {
    path: PathBuf,
}

impl Drop for StagedDirtyDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn has_shell_metachars(command: &str) -> bool {
    command.bytes().any(|b| {
        matches!(
            b,
            b';' | b'&' | b'|' | b'>' | b'<' | b'$' | b'`' | b'\n' | b'\'' | b'"'
        )
    })
}

fn safe_existing_rel_files(cwd: &Path, changed: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in changed {
        let norm = raw.trim().trim_start_matches("./").replace('\\', "/");
        if norm.is_empty() || norm.starts_with('/') || norm.split('/').any(|seg| seg == "..") {
            continue;
        }
        if cwd.join(&norm).is_file() {
            out.push(norm);
        }
    }
    out
}

fn safe_cli_rel_path(rel: &str) -> String {
    if rel.starts_with('-') {
        format!("./{rel}")
    } else {
        rel.to_owned()
    }
}

fn normalize_rust_edition(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "2024" => Some("2024"),
        "2021" => Some("2021"),
        "2018" => Some("2018"),
        "2015" => Some("2015"),
        _ => None,
    }
}

fn cargo_toml_workspace_edition(path: &Path) -> Option<&'static str> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed = crate::toml::parse_toml(&raw).ok()?;
    let ed = parsed
        .get("workspace")
        .and_then(crate::toml::TomlValue::as_table)
        .and_then(|w| w.get("package"))
        .and_then(crate::toml::TomlValue::as_table)
        .and_then(|p| p.get("edition"))
        .and_then(crate::toml::TomlValue::as_str)?;
    normalize_rust_edition(ed)
}

fn cargo_toml_manifest_edition(cwd: &Path, manifest: &Path) -> Option<&'static str> {
    let raw = fs::read_to_string(manifest).ok()?;
    let parsed = crate::toml::parse_toml(&raw).ok()?;
    if let Some(ed_val) = parsed
        .get("package")
        .and_then(crate::toml::TomlValue::as_table)
        .and_then(|pkg| pkg.get("edition"))
    {
        return ed_val
            .as_str()
            .and_then(normalize_rust_edition)
            .or_else(|| {
                (ed_val
                    .as_table()
                    .and_then(|t| t.get("workspace"))
                    .and_then(crate::toml::TomlValue::as_bool)
                    == Some(true))
                .then(|| cargo_toml_workspace_edition(&cwd.join("Cargo.toml")).unwrap_or("2021"))
            });
    }
    cargo_toml_workspace_edition(manifest)
}

fn detect_rust_edition_for_file(cwd: &Path, rel_file: &str) -> &'static str {
    let mut cur = cwd.join(rel_file).parent().map(Path::to_path_buf);
    while let Some(dir) = cur {
        let manifest = dir.join("Cargo.toml");
        if manifest.is_file()
            && let Some(ed) = cargo_toml_manifest_edition(cwd, &manifest)
        {
            return ed;
        }
        if dir == cwd {
            break;
        }
        cur = dir
            .parent()
            .filter(|p| p.starts_with(cwd))
            .map(Path::to_path_buf);
    }
    cargo_toml_workspace_edition(&cwd.join("Cargo.toml")).unwrap_or("2021")
}

fn detect_uniform_rust_edition(cwd: &Path, rs_files: &[String]) -> Option<&'static str> {
    let first = rs_files.first()?;
    let edition = detect_rust_edition_for_file(cwd, first);
    if rs_files
        .iter()
        .skip(1)
        .all(|f| detect_rust_edition_for_file(cwd, f) == edition)
    {
        Some(edition)
    } else {
        None
    }
}

fn link_or_copy(src: &Path, dst: &Path) {
    let is_symlink = fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_symlink());
    if is_symlink || fs::hard_link(src, dst).is_err() {
        let _ = fs::copy(src, dst);
    }
}

fn stage_hardlinked_files(cwd: &Path, files: &[String]) -> StagedDirtyDir {
    let seq = CACHE_SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage = std::env::temp_dir().join(format!(
        "ratchet-gitleaks-stage-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&stage);
    for cfg_name in [".gitleaks.toml", ".gitleaksignore"] {
        let src = cwd.join(cfg_name);
        if src.is_file() {
            let _ = fs::copy(&src, stage.join(cfg_name));
        }
    }
    for rel in files {
        let src = cwd.join(rel);
        let dst = stage.join(rel);
        let _ = dst.parent().map(fs::create_dir_all);
        link_or_copy(&src, &dst);
    }
    StagedDirtyDir { path: stage }
}

fn is_biome_batchable_ext(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "css" | "json" | "jsonc"
            )
        })
}

fn path_matches_target_scope(rel: &str, targets: &[String]) -> bool {
    if targets.is_empty() {
        return true;
    }
    targets.iter().any(|target| {
        let norm = target.trim().trim_start_matches("./").trim_end_matches('/');
        norm.is_empty() || norm == "." || rel == norm || rel.starts_with(&format!("{norm}/"))
    })
}

fn norm_watched_rel(raw: &str) -> String {
    raw.trim().trim_start_matches("./").replace('\\', "/")
}

fn parse_biome_check_rest(rest: &[&str]) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let mut flags = Vec::new();
    let mut targets = Vec::new();
    let mut watched_cfg = Vec::new();
    let mut i = 0;
    let mut after_sep = false;
    while let Some(&tok) = rest.get(i) {
        if after_sep {
            targets.push(tok.to_owned());
            i += 1;
            continue;
        }
        if tok == "--" {
            after_sep = true;
            i += 1;
            continue;
        }
        if !tok.starts_with('-') {
            targets.push(tok.to_owned());
            i += 1;
            continue;
        }
        if let Some((key, val)) = tok.split_once('=') {
            if matches!(
                key,
                "--stdin-file-path" | "--since" | "--staged" | "--changed"
            ) {
                return None;
            }
            if key == "--config-path" {
                watched_cfg.push(norm_watched_rel(val));
            }
            flags.push(tok.to_owned());
            i += 1;
            continue;
        }
        if matches!(
            tok,
            "--config-path"
                | "--diagnostic-level"
                | "--max-diagnostics"
                | "--reporter"
                | "--colors"
                | "--indent-style"
                | "--indent-width"
                | "--line-ending"
                | "--line-width"
                | "--log-level"
                | "--log-kind"
        ) {
            let val = *rest.get(i + 1)?;
            if tok == "--config-path" {
                watched_cfg.push(norm_watched_rel(val));
            }
            flags.push(tok.to_owned());
            flags.push(val.to_owned());
            i += 2;
            continue;
        }
        if matches!(
            tok,
            "--write"
                | "--unsafe"
                | "--no-errors-on-unmatched"
                | "--error-on-warnings"
                | "--formatter-enabled"
                | "--linter-enabled"
                | "--assist-enabled"
                | "--files-ignore-unknown"
                | "--verbose"
        ) {
            flags.push(tok.to_owned());
            i += 1;
            continue;
        }
        return None;
    }
    Some((flags, targets, watched_cfg))
}

fn parse_gitleaks_rest(rest: &[&str]) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let mut flags = Vec::new();
    let mut targets = Vec::new();
    let mut watched_cfg = Vec::new();
    let mut i = 0;
    while let Some(&tok) = rest.get(i) {
        if !tok.starts_with('-') {
            targets.push(tok.to_owned());
            i += 1;
            continue;
        }
        if matches!(tok, "-s" | "--source") {
            let val = *rest.get(i + 1)?;
            targets.push(val.to_owned());
            i += 2;
            continue;
        }
        if let Some((key, val)) = tok.split_once('=') {
            if matches!(key, "-s" | "--source") {
                targets.push(val.to_owned());
                i += 1;
                continue;
            }
            if matches!(
                key,
                "-c" | "--config"
                    | "-b"
                    | "--baseline-path"
                    | "--gitleaks-ignore-path"
                    | "-f"
                    | "--report-format"
                    | "-r"
                    | "--report-path"
                    | "--exit-code"
                    | "--log-level"
                    | "--max-target-megabytes"
                    | "--redact"
            ) {
                if matches!(
                    key,
                    "-c" | "--config" | "-b" | "--baseline-path" | "--gitleaks-ignore-path"
                ) {
                    watched_cfg.push(norm_watched_rel(val));
                }
                flags.push(tok.to_owned());
                i += 1;
                continue;
            }
            return None;
        }
        if matches!(
            tok,
            "-c" | "--config"
                | "-b"
                | "--baseline-path"
                | "--gitleaks-ignore-path"
                | "-f"
                | "--report-format"
                | "-r"
                | "--report-path"
                | "--exit-code"
                | "--log-level"
                | "--max-target-megabytes"
        ) {
            let val = *rest.get(i + 1)?;
            if matches!(
                tok,
                "-c" | "--config" | "-b" | "--baseline-path" | "--gitleaks-ignore-path"
            ) {
                watched_cfg.push(norm_watched_rel(val));
            }
            flags.push(tok.to_owned());
            flags.push(val.to_owned());
            i += 2;
            continue;
        }
        if matches!(
            tok,
            "--no-git"
                | "-v"
                | "--verbose"
                | "--redact"
                | "--no-banner"
                | "--no-color"
                | "--follow-symlinks"
                | "--ignore-gitleaks-allow"
        ) {
            flags.push(tok.to_owned());
            i += 1;
            continue;
        }
        return None;
    }
    Some((flags, targets, watched_cfg))
}

fn try_direct_pnpm_exec(command: &str, cwd: &Path) -> Option<(PathBuf, Vec<String>)> {
    let parts: Vec<&str> = command.split_whitespace().collect();
    let (tool, rest) = match parts.as_slice() {
        ["pnpm", "exec", tool, rest @ ..] if !tool.starts_with('-') => (*tool, rest),
        ["pnpm", "-s" | "--silent", "exec", tool, rest @ ..] if !tool.starts_with('-') => {
            (*tool, rest)
        }
        _ => return None,
    };
    let bin = resolve_node_tool_binary(cwd, tool)?;
    Some((bin, rest.iter().map(|s| (*s).to_owned()).collect()))
}

fn any_watched_changed(changed: &[String], exact_names: &[&str], extra_rel: &[String]) -> bool {
    changed.iter().any(|raw| {
        let norm = norm_watched_rel(raw);
        Path::new(&norm)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| exact_names.contains(&name))
            || extra_rel.iter().any(|cfg| cfg == &norm)
    })
}

fn try_plan_dirty_rustfmt(
    parts: &[&str],
    cwd: &Path,
    changed: &[String],
    existing: &[String],
) -> Option<DirtyCommandPlan> {
    let ["cargo", "fmt", rest @ ..] = parts else {
        return None;
    };
    if !rest.contains(&"--check")
        || !rest
            .iter()
            .all(|tok| matches!(*tok, "--all" | "--check" | "--"))
        || any_watched_changed(
            changed,
            &["Cargo.toml", "rustfmt.toml", ".rustfmt.toml"],
            &[],
        )
    {
        return None;
    }
    let rs_files: Vec<String> = existing
        .iter()
        .filter(|p| Path::new(p).extension().is_some_and(|e| e == "rs"))
        .cloned()
        .collect();
    let edition = detect_uniform_rust_edition(cwd, &rs_files)?;
    let bin = resolve_local_or_path_tool(cwd, "rustfmt")?;
    let mut args = vec![
        String::from("--edition"),
        String::from(edition),
        String::from("--check"),
        String::from("--"),
    ];
    args.extend(rs_files.iter().map(|f| safe_cli_rel_path(f)));
    Some(DirtyCommandPlan::Direct {
        bin,
        args,
        narrowed: true,
    })
}

fn try_plan_dirty_biome(
    parts: &[&str],
    cwd: &Path,
    changed: &[String],
    existing: &[String],
) -> Option<DirtyCommandPlan> {
    let (["biome", "check", rest @ ..]
    | ["pnpm", "exec", "biome", "check", rest @ ..]
    | [
        "pnpm",
        "-s" | "--silent",
        "exec",
        "biome",
        "check",
        rest @ ..,
    ]) = parts
    else {
        return None;
    };
    let (extra_flags, targets, watched_cfg) = parse_biome_check_rest(rest)?;
    if any_watched_changed(
        changed,
        &["biome.json", "biome.jsonc", "package.json"],
        &watched_cfg,
    ) {
        return None;
    }
    let web_files: Vec<String> = existing
        .iter()
        .filter(|p| is_biome_batchable_ext(p) && path_matches_target_scope(p, &targets))
        .cloned()
        .collect();
    if web_files.is_empty() {
        return None;
    }
    let bin = resolve_local_or_path_tool(cwd, "biome")?;
    let mut args = vec![String::from("check")];
    args.extend(extra_flags);
    args.push(String::from("--"));
    args.extend(web_files.iter().map(|f| safe_cli_rel_path(f)));
    Some(DirtyCommandPlan::Direct {
        bin,
        args,
        narrowed: true,
    })
}

fn try_plan_dirty_gitleaks(
    parts: &[&str],
    cwd: &Path,
    changed: &[String],
    existing: &[String],
) -> Option<DirtyCommandPlan> {
    let (use_source_flag, rest) = match parts {
        ["gitleaks", "dir", rest @ ..] => (false, rest),
        ["gitleaks", "detect", rest @ ..] if rest.contains(&"--no-git") => (true, rest),
        _ => return None,
    };
    let (extra_flags, targets, watched_cfg) = parse_gitleaks_rest(rest)?;
    if any_watched_changed(
        changed,
        &[".gitleaks.toml", ".gitleaksignore"],
        &watched_cfg,
    ) {
        return None;
    }
    let scoped_files: Vec<String> = existing
        .iter()
        .filter(|p| path_matches_target_scope(p, &targets))
        .cloned()
        .collect();
    if scoped_files.is_empty() {
        return None;
    }
    let bin = resolve_local_or_path_tool(cwd, "gitleaks")?;
    let mut prefix_args = vec![String::from(if use_source_flag { "detect" } else { "dir" })];
    prefix_args.extend(extra_flags);
    Some(DirtyCommandPlan::StagedGitleaks {
        bin,
        prefix_args,
        use_source_flag,
        files: scoped_files,
    })
}

fn plan_dirty_command(command: &str, cwd: &Path, changed: &[String]) -> DirtyCommandPlan {
    if has_shell_metachars(command) {
        return DirtyCommandPlan::Full;
    }
    let parts: Vec<&str> = command.split_whitespace().collect();
    let existing = safe_existing_rel_files(cwd, changed);
    if !existing.is_empty()
        && let Some(plan) = try_plan_dirty_rustfmt(&parts, cwd, changed, &existing)
            .or_else(|| try_plan_dirty_biome(&parts, cwd, changed, &existing))
            .or_else(|| try_plan_dirty_gitleaks(&parts, cwd, changed, &existing))
    {
        return plan;
    }
    if let Some((bin, args)) = try_direct_pnpm_exec(command, cwd) {
        return DirtyCommandPlan::Direct {
            bin,
            args,
            narrowed: false,
        };
    }
    DirtyCommandPlan::Full
}

fn execute_planned_gate_streaming(
    plan: DirtyCommandPlan,
    command: &str,
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    match plan {
        DirtyCommandPlan::Direct { bin, args, .. } => {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let prog = bin.to_string_lossy();
            execute_program_streaming(&prog, &arg_refs, cwd, on_chunk)
        }
        DirtyCommandPlan::StagedGitleaks {
            bin,
            mut prefix_args,
            use_source_flag,
            files,
        } => {
            let staged = stage_hardlinked_files(cwd, &files);
            let staged_str = staged.path.to_string_lossy().into_owned();
            if use_source_flag {
                prefix_args.push(String::from("--source"));
            }
            prefix_args.push(staged_str);
            let arg_refs: Vec<&str> = prefix_args.iter().map(String::as_str).collect();
            let prog = bin.to_string_lossy();
            execute_program_streaming(&prog, &arg_refs, cwd, on_chunk)
        }
        DirtyCommandPlan::Full => {
            execute_program_streaming("bash", &["-euo", "pipefail", "-c", command], cwd, on_chunk)
        }
    }
}

pub fn execute_gate_streaming_with_changed(
    command: &str,
    cwd: &Path,
    changed: &[String],
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    let plan = plan_dirty_command(command, cwd, changed);
    execute_planned_gate_streaming(plan, command, cwd, on_chunk)
}

pub fn execute_gate_streaming(
    command: &str,
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    execute_gate_streaming_with_changed(command, cwd, &[], on_chunk)
}

fn resolve_daemon_worker_count(ratchet_jobs: Option<&str>, cargo_jobs: Option<&str>) -> usize {
    for candidate in [ratchet_jobs, cargo_jobs].into_iter().flatten() {
        if let Ok(n) = candidate.trim().parse::<usize>()
            && n >= 1
        {
            return n;
        }
    }
    std::thread::available_parallelism()
        .map_or(2, |n| n.get().min(4))
        .max(1)
}

fn daemon_worker_count() -> usize {
    resolve_daemon_worker_count(
        std::env::var("RATCHET_JOBS").ok().as_deref(),
        std::env::var("CARGO_BUILD_JOBS").ok().as_deref(),
    )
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

struct PlannedDaemonSlot {
    idx: usize,
    gate: GateConfig,
    input_fp: String,
    cmd_hash: String,
    cached: Option<CachedGateEntry>,
}

#[allow(clippy::too_many_arguments)]
fn run_uncached_daemon_gates(
    misses: &[PlannedDaemonSlot],
    repo_root: &Path,
    cfg: &RatchetConfig,
    changed: &[String],
    fail_fast: bool,
    stream_events: bool,
    stream: &mut UnixStream,
    state_arc: &Arc<Mutex<DaemonState>>,
) -> Vec<(usize, DaemonGateResult, Option<String>)> {
    if misses.is_empty() {
        return Vec::new();
    }
    let workers = daemon_worker_count().min(misses.len()).max(1);
    let next_pos = AtomicUsize::new(0);
    let stop_flag = AtomicBool::new(false);
    let stream_lock = Mutex::new(stream);
    let out_lock: Mutex<Vec<(usize, DaemonGateResult, Option<String>)>> =
        Mutex::new(Vec::with_capacity(misses.len()));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let next_ref = &next_pos;
            let stop_ref = &stop_flag;
            let misses_ref = misses;
            let stream_ref = &stream_lock;
            let out_ref = &out_lock;
            scope.spawn(move || {
                loop {
                    if fail_fast && stop_ref.load(Ordering::Relaxed) {
                        break;
                    }
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = misses_ref.get(pos) else {
                        break;
                    };
                    let gate_name = item.gate.name.clone();
                    let plan = plan_dirty_command(&item.gate.command, repo_root, changed);
                    let narrowed = plan.is_narrowed();
                    let out = execute_planned_gate_streaming(
                        plan,
                        &item.gate.command,
                        repo_root,
                        &mut |kind, line| {
                            if stream_events && let Ok(mut guard) = stream_ref.lock() {
                                let chunk = JsonValue::Object(vec![
                                    (String::from("event"), JsonValue::Str(String::from("chunk"))),
                                    (String::from("gate"), JsonValue::Str(gate_name.clone())),
                                    (String::from("stream"), JsonValue::Str(kind.to_owned())),
                                    (String::from("line"), JsonValue::Str(line.to_owned())),
                                ])
                                .to_json();
                                write_json_line(*guard, &chunk);
                            }
                        },
                    );
                    let passed = out.exit_code == 0;
                    if !passed && fail_fast {
                        stop_ref.store(true, Ordering::Relaxed);
                    }
                    let (over_ceiling, warn) =
                        compute_ceiling_warning(cfg, &item.gate, out.duration_ms);
                    if !narrowed {
                        let entry = CachedGateEntry {
                            gate_name: item.gate.name.clone(),
                            tier: item.gate.tier.clone(),
                            command: item.gate.command.clone(),
                            command_hash: item.cmd_hash.clone(),
                            input_fingerprint: item.input_fp.clone(),
                            passed,
                            exit_code: out.exit_code,
                            duration_ms: out.duration_ms,
                            stdout: out.stdout.clone(),
                            stderr: out.stderr.clone(),
                        };
                        let mut s = lock_state(state_arc);
                        s.disk_cache.record_entry(entry);
                        s.persist_disk_cache();
                    }
                    let res = DaemonGateResult {
                        name: item.gate.name.clone(),
                        tier: item.gate.tier.clone(),
                        command: item.gate.command.clone(),
                        passed,
                        exit_code: out.exit_code,
                        duration_ms: out.duration_ms,
                        over_ceiling,
                        cache_hit: false,
                        stdout: out.stdout,
                        stderr: out.stderr,
                    };
                    let _ = out_ref
                        .lock()
                        .map(|mut vec_guard| vec_guard.push((item.idx, res, warn)));
                }
            });
        }
    });
    out_lock.into_inner().unwrap_or_default()
}

#[allow(clippy::cast_precision_loss)]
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
    let changed = extract_string_array(req.get("changed"));
    let fail_fast = req
        .get("fail_fast")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let stream_events = req
        .get("stream")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);

    let (repo_root, cfg, slots): (PathBuf, RatchetConfig, Vec<PlannedDaemonSlot>) = {
        let mut state = lock_state(state_arc);
        state.sync_disk_cache();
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
        for (idx, gate) in selected.into_iter().enumerate() {
            let input_fp = graph.gate_fingerprint(
                &repo_root,
                &files,
                &gate,
                &pkg_fps,
                &repo_fp,
                &mut state.file_cache,
            );
            let cmd_hash =
                daemon_command_cache_key(&repo_root, &gate.command, &mut state.file_cache);
            let cached = state.disk_cache.lookup(&gate.name, &input_fp, &cmd_hash);
            plan.push(PlannedDaemonSlot {
                idx,
                gate,
                input_fp,
                cmd_hash,
                cached,
            });
        }
        (repo_root, cfg, plan)
    };

    let check_start = Instant::now();
    let cutoff = if fail_fast {
        slots
            .iter()
            .position(|s| s.cached.as_ref().is_some_and(|c| !c.passed))
            .map_or(slots.len(), |p| p + 1)
    } else {
        slots.len()
    };

    let mut ordered_results: BTreeMap<usize, (DaemonGateResult, Option<String>)> = BTreeMap::new();
    let mut misses = Vec::new();
    for slot in slots.into_iter().take(cutoff) {
        if let Some(cached) = slot.cached {
            let (over_ceiling, warn) =
                compute_ceiling_warning(&cfg, &slot.gate, cached.duration_ms);
            let res = DaemonGateResult {
                name: slot.gate.name,
                tier: slot.gate.tier,
                command: slot.gate.command,
                passed: cached.passed,
                exit_code: cached.exit_code,
                duration_ms: 0,
                over_ceiling,
                cache_hit: true,
                stdout: cached.stdout,
                stderr: cached.stderr,
            };
            ordered_results.insert(slot.idx, (res, warn));
        } else {
            misses.push(slot);
        }
    }

    for (idx, res, warn) in run_uncached_daemon_gates(
        &misses,
        &repo_root,
        &cfg,
        &changed,
        fail_fast,
        stream_events,
        stream,
        state_arc,
    ) {
        ordered_results.insert(idx, (res, warn));
    }

    let mut results = Vec::with_capacity(ordered_results.len());
    let mut ceiling_warnings = Vec::new();
    let mut tier_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut hits = 0u64;
    let mut misses_count = 0u64;
    let mut all_passed = true;

    for (_idx, (gate_res, warn)) in ordered_results {
        if gate_res.cache_hit {
            hits = hits.saturating_add(1);
        } else {
            misses_count = misses_count.saturating_add(1);
        }
        if let Some(w) = warn {
            ceiling_warnings.push(w);
        }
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
        let mut s = lock_state(state_arc);
        s.disk_cache.cache_hits = s.disk_cache.cache_hits.saturating_add(hits);
        s.disk_cache.cache_misses = s.disk_cache.cache_misses.saturating_add(misses_count);
        s.persist_disk_cache();
    }

    let report = DaemonCheckReport {
        passed: all_passed,
        total_ms: u64::try_from(check_start.elapsed().as_millis()).unwrap_or(u64::MAX),
        cache_hits: hits,
        cache_misses: misses_count,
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
    state.sync_disk_cache();
    let mut removed = Vec::new();
    if all || paths.is_empty() {
        removed = state.disk_cache.clear_all();
    } else {
        let _ = state.refresh_workspace();
        let affected = RatchetConfig::load(&state.repo_root.join(CONFIG_FILENAME))
            .map(|cfg| state.graph.affected_gates(&cfg, &paths))
            .unwrap_or_default();
        for gate_name in affected {
            if state.disk_cache.remove_gate(&gate_name) {
                removed.push(gate_name);
            }
        }
    }
    state.persist_disk_cache_inner(false);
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
type TreeSnapshot = (BTreeMap<String, FileSig>, Option<String>);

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
    let git_sig = git_state_fingerprint(root);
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
        state.sync_disk_cache();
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
                if affected.contains(&gate.name)
                    || (changed_paths.is_empty() && is_git_state_gate(gate))
                {
                    state.disk_cache.remove_gate(&gate.name);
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
            let cmd_hash =
                daemon_command_cache_key(&repo_root, &gate.command, &mut state.file_cache);
            let already_valid = state
                .disk_cache
                .lookup(&gate.name, &input_fp, &cmd_hash)
                .is_some();
            if !already_valid {
                to_run.push((repo_root.clone(), gate.clone(), input_fp, cmd_hash));
            }
        }
        (cfg.project.name, to_run)
    };

    if plan.is_empty() {
        return;
    }
    let workers = daemon_worker_count().min(plan.len()).max(1);
    let next_idx = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let next_ref = &next_idx;
            let plan_ref = &plan;
            let proj_ref = &project_name;
            scope.spawn(move || {
                loop {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    let Some((repo_root, gate, input_fp, cmd_hash)) = plan_ref.get(idx) else {
                        break;
                    };
                    let out = execute_gate_streaming(&gate.command, repo_root, &mut noop_stream);
                    let passed = out.exit_code == 0;
                    emit_gate_run_telemetry(
                        repo_root,
                        proj_ref,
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
                        command_hash: cmd_hash.clone(),
                        input_fingerprint: input_fp.clone(),
                        passed,
                        exit_code: out.exit_code,
                        duration_ms: out.duration_ms,
                        stdout: out.stdout,
                        stderr: out.stderr,
                    };
                    let mut s = lock_state(state_arc);
                    s.disk_cache.record_entry(entry);
                    s.disk_cache.prewarmed = s.disk_cache.prewarmed.saturating_add(1);
                    s.persist_disk_cache();
                }
            });
        }
    });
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
    let mut state = lock_state(state_arc);
    state.persist_disk_cache();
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
        CachedGateEntry, DaemonCacheDisk, DaemonCheckRequest, DaemonConfig, DaemonError,
        DaemonState, DaemonStatus, cache_path_for_repo, check_via_daemon, command_hash,
        default_socket_path, diff_snapshots, execute_gate_streaming, execute_program_streaming,
        pid_path_for_socket, ping, prewarm_affected_gates, query_status, query_workspace,
        resolve_socket_path, run_daemon_foreground, send_invalidate, send_shutdown,
        send_single_request, snapshot_tree, start_daemon_background, tier_rank,
    };
    use crate::config::CONFIG_FILENAME;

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
            thread::sleep(Duration::from_millis(20));
            if let Ok(st) = query_status(&sock)
                && st.prewarmed > 0
            {
                saw_prewarm = true;
                break;
            }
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

    #[test]
    fn shared_common_dir_cache_syncs_across_linked_worktrees_and_direct_pnpm_exec()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("linked-worktrees");
        let run_git = |cwd: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status();
            assert!(status.is_ok_and(|s| s.success()));
        };
        run_git(&dir, &["init", "-q", "-b", "main"]);
        write_file(&dir, "src/lib.rs", "pub fn v() -> i32 { 1 }\n");
        let counter = dir.join("runs.count");
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"shared\"\nschema_version = 1\n\
                 [[gate]]\nname = \"g-fast\"\ntier = \"0\"\ncommand = \"echo 1 >> '{}'\"\npaths = [\"src/**\"]\n\
                 [[gate]]\nname = \"commits\"\ntier = \"0\"\ncommand = \"git log -1 --format=%s HEAD | grep -q '^feat'\"\npaths = [\"src/**\"]\n",
                counter.display()
            ),
        );
        write_file(&dir, ".gitignore", "runs.count\n");
        run_git(&dir, &["add", "."]);
        run_git(&dir, &["commit", "-q", "-m", "feat: seed"]);

        let wt = temp_repo("linked-wt-b");
        let _ = fs::remove_dir_all(&wt);
        run_git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/wt-b",
                &wt.to_string_lossy(),
            ],
        );
        assert_eq!(cache_path_for_repo(&dir), cache_path_for_repo(&wt));

        let sock_a = dir.join(".ratchet/a.sock");
        let sock_b = wt.join(".ratchet/b.sock");
        let handle_a = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock_a.clone(),
            poll_ms: 0,
            watch: false,
        })?;
        let handle_b = start_daemon_background(DaemonConfig {
            repo_root: wt.clone(),
            socket_path: sock_b.clone(),
            poll_ms: 0,
            watch: false,
        })?;

        let req = DaemonCheckRequest {
            tiers: vec![String::from("0")],
            ..DaemonCheckRequest::default()
        };
        let rep_a = check_via_daemon(&sock_a, &req, &mut noop_chunk)?;
        assert!(rep_a.passed);
        assert_eq!(rep_a.cache_misses, 2);

        let rep_b = check_via_daemon(&sock_b, &req, &mut noop_chunk)?;
        assert!(rep_b.passed);
        assert_eq!(rep_b.cache_hits, 2);
        assert_eq!(rep_b.cache_misses, 0);

        run_git(
            &wt,
            &["commit", "--allow-empty", "-q", "-m", "bad commit msg"],
        );
        let rep_bad_commit = check_via_daemon(&sock_b, &req, &mut noop_chunk)?;
        assert!(!rep_bad_commit.passed);
        assert_eq!(rep_bad_commit.cache_hits, 1);
        assert_eq!(rep_bad_commit.cache_misses, 1);

        let local_bin = dir.join("node_modules/.bin/demo-tool");
        write_file(
            &dir,
            "node_modules/.bin/demo-tool",
            "#!/bin/sh\necho direct-ok:$1\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&local_bin, fs::Permissions::from_mode(0o755))?;
        }
        let direct_out = execute_gate_streaming("pnpm exec demo-tool arg1", &dir, &mut noop_out);
        assert_eq!(direct_out.exit_code, 0);
        assert!(direct_out.stdout.contains("direct-ok:arg1"));
        let direct_silent =
            execute_gate_streaming("pnpm --silent exec demo-tool arg2", &dir, &mut noop_out);
        assert_eq!(direct_silent.exit_code, 0);
        assert!(direct_silent.stdout.contains("direct-ok:arg2"));

        let mut big_disk = DaemonCacheDisk::default();
        for idx in 0..(super::MAX_HISTORY_ENTRIES + 4) {
            big_disk.record_entry(super::CachedGateEntry {
                gate_name: String::from("g"),
                tier: String::from("0"),
                command: String::from("true"),
                command_hash: format!("c{idx}"),
                input_fingerprint: format!("f{idx}"),
                passed: true,
                exit_code: 0,
                duration_ms: 1,
                stdout: String::new(),
                stderr: String::new(),
            });
        }
        assert_eq!(big_disk.history.len(), super::MAX_HISTORY_ENTRIES);

        handle_a.stop();
        handle_b.stop();
        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn daemon_worker_count_and_fail_fast_stop_across_uncached_gates()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(super::resolve_daemon_worker_count(Some("3"), None), 3);
        assert_eq!(super::resolve_daemon_worker_count(Some("0"), Some("2")), 2);
        assert!(super::resolve_daemon_worker_count(None, None) >= 1);

        let dir = temp_repo("daemon-fail-fast");
        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"ff\"\nschema_version = 1\n\
             [[gate]]\nname = \"f1\"\ntier = \"0\"\ncommand = \"false\"\n\
             [[gate]]\nname = \"f2\"\ntier = \"0\"\ncommand = \"sleep 0.05 && false\"\n\
             [[gate]]\nname = \"f3\"\ntier = \"0\"\ncommand = \"false\"\n\
             [[gate]]\nname = \"f4\"\ntier = \"0\"\ncommand = \"false\"\n\
             [[gate]]\nname = \"f5\"\ntier = \"0\"\ncommand = \"false\"\n",
        );
        let sock = dir.join(".ratchet/ff.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;
        let ff_req = DaemonCheckRequest {
            tiers: vec![String::from("0")],
            fail_fast: true,
            ..DaemonCheckRequest::default()
        };
        let rep = check_via_daemon(&sock, &ff_req, &mut noop_chunk)?;
        assert!(!rep.passed);
        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn dirty_file_rustfmt_biome_and_hardlinked_gitleaks_staging_work()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("dirty-batching");
        write_file(
            &dir,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_file(&dir, "src/lib.rs", "pub fn ok() -> i32 {\n    1\n}\n");
        write_file(&dir, "web/app.ts", "export const x = 1;\n");
        write_file(&dir, ".gitleaks.toml", "[allowlist]\n");

        assert_eq!(
            super::detect_rust_edition_for_file(&dir, "src/lib.rs"),
            "2024"
        );
        let no_cargo = temp_repo("dirty-no-cargo");
        assert_eq!(
            super::detect_rust_edition_for_file(&no_cargo, "src/lib.rs"),
            "2021"
        );
        let _ = fs::remove_dir_all(&no_cargo);

        for (tool, body) in [
            ("rustfmt", "#!/bin/sh\necho FMT:$*\n"),
            ("biome", "#!/bin/sh\necho BIOME:$*\n"),
            (
                "gitleaks",
                "#!/bin/sh\nlast=\"\"\nfor a in \"$@\"; do last=\"$a\"; done\necho LEAKS:$*:HAS_TS=$(test -f \"$last/web/app.ts\" && echo yes || echo no)\n",
            ),
        ] {
            let p = dir.join("node_modules/.bin").join(tool);
            write_file(&dir, &format!("node_modules/.bin/{tool}"), body);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
            }
        }

        let fmt_out = super::execute_gate_streaming_with_changed(
            "cargo fmt --all -- --check",
            &dir,
            &[
                String::from("src/lib.rs"),
                String::from("../escape.rs"),
                String::from("src/missing.rs"),
            ],
            &mut noop_out,
        );
        assert_eq!(fmt_out.exit_code, 0);
        assert!(
            fmt_out
                .stdout
                .contains("FMT:--edition 2024 --check -- src/lib.rs")
        );

        let biome_out = super::execute_gate_streaming_with_changed(
            "pnpm exec biome check --config-path biome.json --diagnostic-level=error --write .",
            &dir,
            &[String::from("web/app.ts")],
            &mut noop_out,
        );
        assert_eq!(biome_out.exit_code, 0);
        assert!(biome_out.stdout.contains(
            "BIOME:check --config-path biome.json --diagnostic-level=error --write -- web/app.ts"
        ));

        let leaks_dir = super::execute_gate_streaming_with_changed(
            "gitleaks dir --config .gitleaks.toml --log-level warn --redact=80 --redact .",
            &dir,
            &[String::from("web/app.ts")],
            &mut noop_out,
        );
        assert_eq!(leaks_dir.exit_code, 0);
        assert!(
            leaks_dir.stdout.contains(
                "LEAKS:dir --config .gitleaks.toml --log-level warn --redact=80 --redact "
            )
        );
        assert!(leaks_dir.stdout.contains("HAS_TS=yes"));

        let leaks_detect = super::execute_gate_streaming_with_changed(
            "gitleaks detect --no-git --baseline-path=base.json --source .",
            &dir,
            &[String::from("web/app.ts")],
            &mut noop_out,
        );
        assert_eq!(leaks_detect.exit_code, 0);
        assert!(leaks_detect.stdout.contains("--baseline-path=base.json"));
        assert!(leaks_detect.stdout.contains("--source"));
        assert!(leaks_detect.stdout.contains("HAS_TS=yes"));

        let staged = super::stage_hardlinked_files(&dir, &[String::from("web/app.ts")]);
        let staged_path = staged.path.clone();
        assert!(staged_path.join(".gitleaks.toml").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let src_ino = fs::metadata(dir.join("web/app.ts"))?.ino();
            let dst_ino = fs::metadata(staged_path.join("web/app.ts"))?.ino();
            assert_eq!(src_ino, dst_ino);
        }
        let copy_target = dir.join("copy-fallback.ts");
        fs::write(&copy_target, "old\n")?;
        super::link_or_copy(&dir.join("web/app.ts"), &copy_target);
        assert_eq!(fs::read_to_string(&copy_target)?, "export const x = 1;\n");
        drop(staged);
        assert!(!staged_path.exists());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn plan_dirty_command_fallbacks_work() {
        let dir = temp_repo("dirty-fallbacks");
        write_file(&dir, "Cargo.toml", "[package]\nname = \"d\"\n");
        write_file(&dir, "src/lib.rs", "pub fn x() {}\n");
        write_file(&dir, "web/app.ts", "export const x = 1;\n");
        write_file(&dir, ".gitleaks.toml", "[allowlist]\n");
        write_file(&dir, "biome.json", "{}\n");
        assert_eq!(
            super::plan_dirty_command(
                "cargo fmt --all -- --check",
                &dir,
                &[String::from("Cargo.toml"), String::from("src/lib.rs")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command("echo a && echo b", &dir, &[String::from("src/lib.rs")]),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "cargo fmt --all -- --check",
                &dir,
                &[String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command("biome check .", &dir, &[String::from("src/lib.rs")]),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command("biome check .", &dir, &[String::from("biome.json")]),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command("gitleaks dir .", &dir, &[String::from(".gitleaks.toml")]),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "biome check --unknown-flag .",
                &dir,
                &[String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "biome check --stdin-file-path=a.ts .",
                &dir,
                &[String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "gitleaks dir --unknown-flag .",
                &dir,
                &[String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "gitleaks dir --unknown-eq=1 .",
                &dir,
                &[String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "biome check --config-path=custom.json -- web/app.ts",
                &dir,
                &[String::from("custom.json"), String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "gitleaks detect --no-git --source=. --config custom.toml",
                &dir,
                &[String::from("custom.toml"), String::from("web/app.ts")],
            ),
            super::DirtyCommandPlan::Full
        );
        assert_eq!(
            super::plan_dirty_command(
                "gitleaks dir -c custom.toml web",
                &dir,
                &[String::from("src/lib.rs")],
            ),
            super::DirtyCommandPlan::Full
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dirty_narrowed_daemon_pass_never_poisons_subsequent_full_check() {
        let dir = temp_repo("dirty-no-poison");
        write_file(
            &dir,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_file(&dir, "src/good.rs", "pub fn good() -> i32 { 1 }\n");
        write_file(&dir, "src/bad.rs", "BAD_UNTIDY\n");
        write_file(
            &dir,
            "node_modules/.bin/rustfmt",
            "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    *bad.rs) echo BAD_FOUND; exit 1 ;;\n  esac\ndone\necho FMT_OK:$*\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(
                dir.join("node_modules/.bin/rustfmt"),
                fs::Permissions::from_mode(0o755),
            );
        }
        write_file(
            &dir,
            CONFIG_FILENAME,
            concat!(
                "[project]\nname = \"demo\"\nschema_version = 1\n",
                "[[gate]]\nname = \"fmt\"\ntier = \"0\"\ncommand = \"cargo fmt --all -- --check\"\n",
            ),
        );
        let sock = dir.join(".ratchet/test.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 5_000,
            watch: false,
        });
        assert!(handle.is_ok());

        let dirty_rep = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                changed: vec![String::from("src/good.rs")],
                stream: false,
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(dirty_rep.is_ok_and(|r| r.passed && r.cache_hits == 0));

        let full_rep = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                changed: Vec::new(),
                stream: false,
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(full_rep.is_ok_and(|r| !r.passed && r.cache_hits == 0));

        let _ = handle.map(super::DaemonHandle::stop);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dirty_batching_hardens_flag_injection_symlinks_and_virtual_edition_2024()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("dirty-hardening");
        write_file(
            &dir,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/a\", \"crates/b\", \"crates/c\"]\n\n[workspace.package]\nedition = \"2024\"\n",
        );
        write_file(
            &dir,
            "crates/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition.workspace = true\n",
        );
        write_file(&dir, "crates/a/src/lib.rs", "pub fn a() {}\n");
        write_file(
            &dir,
            "crates/b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        );
        write_file(&dir, "crates/b/src/lib.rs", "pub fn b() {}\n");
        write_file(
            &dir,
            "crates/c/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2015\"\n",
        );
        write_file(&dir, "crates/c/src/lib.rs", "pub fn c() {}\n");
        write_file(&dir, "-dash.rs", "pub fn dash() {}\n");
        write_file(&dir, "-dash.ts", "export const d = 1;\n");
        write_file(&dir, "secret_target.txt", "SECRET_VALUE=123\n");
        let _ = fs::create_dir_all(dir.join("sub"));
        #[cfg(unix)]
        std::os::unix::fs::symlink("../secret_target.txt", dir.join("sub/link.txt"))?;

        assert_eq!(
            super::detect_rust_edition_for_file(&dir, "crates/a/src/lib.rs"),
            "2024"
        );
        assert_eq!(
            super::detect_rust_edition_for_file(&dir, "crates/b/src/lib.rs"),
            "2018"
        );
        assert_eq!(
            super::detect_rust_edition_for_file(&dir, "crates/c/src/lib.rs"),
            "2015"
        );
        assert_eq!(
            super::detect_rust_edition_for_file(&dir, "-dash.rs"),
            "2024"
        );
        assert_eq!(super::normalize_rust_edition("2021"), Some("2021"));
        assert_eq!(super::normalize_rust_edition("unknown"), None);
        assert_eq!(
            super::detect_uniform_rust_edition(
                &dir,
                &[
                    String::from("crates/a/src/lib.rs"),
                    String::from("crates/b/src/lib.rs"),
                ]
            ),
            None
        );

        let virt_only = temp_repo("dirty-virtual-member-2024");
        write_file(
            &virt_only,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/x\"]\n",
        );
        write_file(
            &virt_only,
            "crates/x/Cargo.toml",
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_file(&virt_only, "crates/x/src/lib.rs", "pub fn x() {}\n");
        assert_eq!(
            super::detect_rust_edition_for_file(&virt_only, "crates/x/src/lib.rs"),
            "2024"
        );
        let _ = fs::remove_dir_all(&virt_only);

        for tool in ["rustfmt", "biome", "gitleaks"] {
            let p = dir.join("node_modules/.bin").join(tool);
            write_file(&dir, &format!("node_modules/.bin/{tool}"), "#!/bin/sh\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
            }
        }
        let fmt_plan = super::plan_dirty_command(
            "cargo fmt --all -- --check",
            &dir,
            &[String::from("-dash.rs")],
        );
        assert!(fmt_plan.is_narrowed());
        assert!(matches!(
            fmt_plan,
            super::DirtyCommandPlan::Direct { ref args, .. }
                if args.windows(2).any(|w| w == ["--", "./-dash.rs"])
        ));
        let biome_plan = super::plan_dirty_command(
            "pnpm -s exec biome check --diagnostic-level error",
            &dir,
            &[String::from("-dash.ts")],
        );
        assert!(biome_plan.is_narrowed());
        assert!(matches!(
            biome_plan,
            super::DirtyCommandPlan::Direct { ref args, .. }
                if args.windows(2).any(|w| w == ["--", "./-dash.ts"])
        ));
        let leaks_plan =
            super::plan_dirty_command("gitleaks dir .", &dir, &[String::from("sub/link.txt")]);
        assert!(leaks_plan.is_narrowed());

        #[cfg(unix)]
        {
            let staged = super::stage_hardlinked_files(&dir, &[String::from("sub/link.txt")]);
            let staged_link = staged.path.join("sub/link.txt");
            assert!(!fs::symlink_metadata(&staged_link)?.file_type().is_symlink());
            assert_eq!(fs::read_to_string(&staged_link)?, "SECRET_VALUE=123\n");
        }
        assert!(!super::DirtyCommandPlan::Full.is_narrowed());
        let direct_pnpm = super::plan_dirty_command("pnpm exec biome --version", &dir, &[]);
        assert!(!direct_pnpm.is_narrowed());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn shared_daemon_cache_lock_serializes_concurrent_persist_without_lost_updates()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("cache-lock-merge");
        let cache_path = dir.join("shared/ratchet-daemon-cache.json");
        let lock_path = cache_path.with_extension("lock");
        let _ = fs::create_dir_all(dir.join("shared"));

        fs::write(&lock_path, "999999999 0\n")?;
        assert!(super::is_stale_cache_lock(&lock_path));
        let reaped = super::CacheDiskLock::acquire(&cache_path);
        assert!(reaped.is_some());
        assert!(super::CacheDiskLock::acquire_with_attempts(&cache_path, 2).is_none());
        drop(reaped);
        assert!(!lock_path.exists());

        fs::write(&lock_path, "")?;
        assert!(!super::is_stale_cache_lock(&lock_path));
        let _ = fs::remove_file(&lock_path);

        assert!(
            super::CacheDiskLock::acquire_with_attempts(
                &dir.join("shared/ratchet-daemon-cache.json"),
                0,
            )
            .is_none()
        );
        let unwritable = dir.join("not-a-dir");
        fs::write(&unwritable, "file")?;
        assert!(
            super::CacheDiskLock::acquire_with_attempts(&unwritable.join("cache.json"), 1)
                .is_none()
        );

        let entry_for = |name: &str, fp: &str| CachedGateEntry {
            gate_name: name.to_owned(),
            tier: String::from("0"),
            command: format!("echo {name}"),
            command_hash: command_hash(&format!("echo {name}")),
            input_fingerprint: fp.to_owned(),
            passed: true,
            exit_code: 0,
            duration_ms: 5,
            stdout: String::new(),
            stderr: String::new(),
        };

        let mut st_a = DaemonState::new(dir.clone(), dir.join("a.sock"));
        st_a.cache_path = cache_path.clone();
        let mut st_b = DaemonState::new(dir.clone(), dir.join("b.sock"));
        st_b.cache_path = cache_path.clone();
        let t_a = thread::spawn(move || {
            for i in 0..8 {
                let name = format!("gate-a-{i}");
                st_a.disk_cache.record_entry(entry_for(&name, "fp-a"));
                st_a.persist_disk_cache();
            }
        });
        let t_b = thread::spawn(move || {
            for i in 0..8 {
                let name = format!("gate-b-{i}");
                st_b.disk_cache.record_entry(entry_for(&name, "fp-b"));
                st_b.persist_disk_cache();
            }
        });
        let _ = t_a.join();
        let _ = t_b.join();

        let loaded = DaemonCacheDisk::load(&cache_path);
        for i in 0..8 {
            let na = format!("gate-a-{i}");
            let nb = format!("gate-b-{i}");
            assert!(
                loaded
                    .lookup(&na, "fp-a", &command_hash(&format!("echo {na}")))
                    .is_some(),
                "lost {na}"
            );
            assert!(
                loaded
                    .lookup(&nb, "fp-b", &command_hash(&format!("echo {nb}")))
                    .is_some(),
                "lost {nb}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn daemon_shutdown_preserves_peer_cache_entries_written_after_startup()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("shutdown-preserves-peer-cache");
        let init_status = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q"])
            .status()?;
        assert!(init_status.success());
        let cache_path = cache_path_for_repo(&dir);
        assert!(cache_path.ends_with(".git/ratchet-daemon-cache.json"));

        let sock = dir.join(".ratchet/shutdown.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;
        assert!(ping(&sock).is_ok());

        let mut peer_state = DaemonState::new(dir.clone(), dir.join(".ratchet/peer.sock"));
        peer_state.disk_cache.record_entry(CachedGateEntry {
            gate_name: String::from("peer-gate"),
            tier: String::from("0"),
            command: String::from("echo peer-ok"),
            command_hash: command_hash("echo peer-ok"),
            input_fingerprint: String::from("peer-fp"),
            passed: true,
            exit_code: 0,
            duration_ms: 3,
            stdout: String::new(),
            stderr: String::new(),
        });
        peer_state.persist_disk_cache();

        handle.stop();

        let loaded = DaemonCacheDisk::load(&cache_path);
        assert!(
            loaded
                .lookup("peer-gate", "peer-fp", &command_hash("echo peer-ok"))
                .is_some(),
            "daemon shutdown clobbered peer cache entry"
        );
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn daemon_cache_key_changes_with_version_and_binary_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("cache-key-identity");
        let first_bin = dir.join("ratchet-first");
        let second_bin = dir.join("ratchet-second");
        fs::write(&first_bin, b"binary-a")?;
        fs::write(&second_bin, b"binary-b-longer")?;
        let first_bin_s = first_bin.to_string_lossy().into_owned();
        let second_bin_s = second_bin.to_string_lossy().into_owned();
        let mut fc = crate::workspace::FileFingerprintCache::default();

        let k_v1 = super::daemon_command_cache_key_with(
            &dir,
            "echo ok",
            &mut fc,
            "1.0.10",
            Some(&first_bin_s),
            None,
        );
        let k_v2 = super::daemon_command_cache_key_with(
            &dir,
            "echo ok",
            &mut fc,
            "1.1.1",
            Some(&first_bin_s),
            None,
        );
        let k_bin_b = super::daemon_command_cache_key_with(
            &dir,
            "echo ok",
            &mut fc,
            "1.1.1",
            Some(&second_bin_s),
            None,
        );
        let k_exe_fallback = super::daemon_command_cache_key_with(
            &dir,
            "echo ok",
            &mut fc,
            "1.1.1",
            Some("  "),
            Some(first_bin),
        );
        let k_unknown =
            super::daemon_command_cache_key_with(&dir, "echo ok", &mut fc, "1.1.1", None, None);

        assert_ne!(k_v1, k_v2);
        assert_ne!(k_v2, k_bin_b);
        assert_eq!(k_v2, k_exe_fallback);
        assert_ne!(k_v2, k_unknown);
        let k_missing = super::daemon_command_cache_key_with(
            &dir,
            "echo ok",
            &mut fc,
            "1.1.1",
            Some("/nonexistent/ratchet"),
            None,
        );
        assert_ne!(k_v2, k_missing);

        let mut cache = DaemonCacheDisk::default();
        cache.record_entry(CachedGateEntry {
            gate_name: String::from("lint"),
            tier: String::from("0"),
            command: String::from("echo ok"),
            command_hash: k_v1,
            input_fingerprint: String::from("fp"),
            passed: true,
            exit_code: 0,
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
        });
        assert!(cache.lookup("lint", "fp", &k_v2).is_none());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
