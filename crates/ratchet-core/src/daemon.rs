use crate::json::JsonValue;
use crate::verdict_cache::workspace_subdir;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

mod cache;
mod narrow;
mod protocol;
mod scheduler;
mod service_pool;
mod watch;

use cache::{CacheDiskLock, daemon_command_cache_key};
pub use cache::{CachedGateEntry, DaemonCacheDisk, command_hash};
pub use narrow::{execute_gate_streaming, execute_gate_streaming_with_changed};
use narrow::{execute_planned_gate_streaming, plan_dirty_command};
pub use protocol::{
    DaemonHandle, check_via_daemon, execute_program_streaming, ping, query_status, query_workspace,
    run_daemon_foreground, send_edit_notify, send_edit_notify_to_socket, send_invalidate,
    send_shutdown, start_daemon_background,
};
#[allow(clippy::wildcard_imports)]
pub use scheduler::*;
#[allow(clippy::wildcard_imports)]
pub use service_pool::*;
#[allow(clippy::wildcard_imports)]
pub use watch::*;

pub const DAEMON_SOCK_ENV: &str = "RATCHET_DAEMON_SOCK";
pub const DAEMON_AUTO_ENV: &str = "RATCHET_DAEMON";
pub const DEFAULT_SOCKET_REL: &str = ".ratchet/ratchetd.sock";
pub const DEFAULT_POLL_MS: u64 = 500;
pub const DEFAULT_DEBOUNCE_MS: u64 = 250;
pub(super) const MAX_HISTORY_ENTRIES: usize = 256;
pub(super) static CACHE_SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
pub(super) static CACHE_LOCK_SEQ: AtomicU64 = AtomicU64::new(0);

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
    workspace_subdir(repo_root, "daemon-state.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct DaemonGateResult {
    pub name: String,
    pub tier: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub over_ceiling: bool,
    pub cache_hit: bool,
    pub narrowed: bool,
    pub blocked_by: Option<String>,
    pub stdout: String,
    pub stderr: String,
}

impl DaemonGateResult {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let mut fields = vec![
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
            (String::from("narrowed"), JsonValue::Bool(self.narrowed)),
            (String::from("stdout"), JsonValue::Str(self.stdout.clone())),
            (String::from("stderr"), JsonValue::Str(self.stderr.clone())),
        ];
        if let Some(ref upstream) = self.blocked_by {
            fields.push((String::from("blocked_by"), JsonValue::Str(upstream.clone())));
        }
        JsonValue::Object(fields)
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
            narrowed: val
                .get("narrowed")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            blocked_by: val
                .get("blocked_by")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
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
    pub contradictions: Vec<String>,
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
            (
                String::from("contradictions"),
                JsonValue::Array(
                    self.contradictions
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
        let contradictions = val
            .get("contradictions")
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
            contradictions,
        })
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        self.format_text_with_verbose(false)
    }

    #[must_use]
    pub fn format_text_with_verbose(&self, verbose: bool) -> String {
        let mut out = String::new();
        for res in &self.results {
            if let Some(ref upstream) = res.blocked_by {
                let _ = writeln!(
                    out,
                    "[BLOCKED] tier {} {} (blocked_by: {upstream})",
                    res.tier, res.name
                );
                continue;
            }
            let status = if res.passed { "PASS" } else { "FAIL" };
            let tag = if res.cache_hit {
                " [cached]"
            } else if res.narrowed {
                " [narrowed]"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "[{status}] tier {} {} ({}ms){tag}",
                res.tier, res.name, res.duration_ms
            );
            if !res.passed {
                let card = crate::failure_card::extract_failure_card(
                    &res.name,
                    &res.command,
                    &res.stdout,
                    &res.stderr,
                );
                out.push_str(&card.format_5_lines());
                if verbose && !res.stderr.trim().is_empty() {
                    let _ = writeln!(out, "  stderr: {}", res.stderr.trim());
                }
            }
        }
        for warn in &self.ceiling_warnings {
            let _ = writeln!(out, "WARN: {warn}");
        }
        for contradiction in &self.contradictions {
            let _ = writeln!(out, "{contradiction}");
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
    pub first: Vec<String>,
    pub serial: Vec<String>,
    pub stream: bool,
    pub fail_fast: bool,
    pub verdict_shadow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    pub repo_root: PathBuf,
    pub socket_path: PathBuf,
    pub poll_ms: u64,
    pub debounce_ms: u64,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: true,
        }
    }
}

#[cfg(test)]
use cache::{daemon_command_cache_key_with, is_stale_cache_lock};
#[cfg(test)]
use narrow::{
    DirtyCommandPlan, detect_rust_edition_for_file, detect_uniform_rust_edition, link_or_copy,
    normalize_rust_edition, stage_hardlinked_files,
};
#[cfg(test)]
use protocol::{
    DaemonState, diff_snapshots, prewarm_affected_gates, resolve_daemon_worker_count,
    send_single_request, snapshot_tree, tier_rank,
};
#[cfg(test)]
use watch::next_idle_wait_ms;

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
        CachedGateEntry, DEFAULT_DEBOUNCE_MS, DaemonCacheDisk, DaemonCheckRequest, DaemonConfig,
        DaemonError, DaemonState, DaemonStatus, DirtyCommandPlan, cache_path_for_repo,
        check_via_daemon, command_hash, default_socket_path, diff_snapshots,
        execute_gate_streaming, execute_program_streaming, pid_path_for_socket, ping,
        prewarm_affected_gates, query_status, query_workspace, resolve_socket_path,
        run_daemon_foreground, send_invalidate, send_shutdown, send_single_request, snapshot_tree,
        start_daemon_background, tier_rank,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: 20,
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
        assert_eq!(rep.cache_hits, 0);
        assert_eq!(rep.cache_misses, 1);
        assert_eq!(rep.ceiling_warnings.len(), 2);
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
        assert!(!ff_res.results[0].cache_hit);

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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: 20,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;
        let handle_b = start_daemon_background(DaemonConfig {
            repo_root: wt.clone(),
            socket_path: sock_b.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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
            debounce_ms: 20,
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
        assert!(cache_path.ends_with("daemon-state.json"));
        assert!(!cache_path.starts_with(&dir));

        let sock = dir.join(".ratchet/shutdown.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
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

    #[test]
    fn daemon_verdict_shadow_detects_poisoned_verdict_and_revokes_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("verdict-shadow");
        let flag_dir = temp_repo("verdict-shadow-flag");
        let ext_flag = flag_dir.join("fail.flag");
        let gate_cmd = format!(
            "if [ -f '{}' ]; then exit 1; else echo ok; fi",
            ext_flag.display()
        );
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"shadow\"\nschema_version = 1\n\n[[gate]]\nname = \"shadow-g\"\ntier = \"0\"\ncommand = \"{gate_cmd}\"\n"
            ),
        );
        let sock = dir.join(".ratchet/shadow.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;

        let warm = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                gate: Some(String::from("shadow-g")),
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(
            warm.as_ref()
                .is_ok_and(|r| r.passed && r.contradictions.is_empty())
        );

        let agree = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                gate: Some(String::from("shadow-g")),
                verdict_shadow: true,
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(
            agree.as_ref().is_ok_and(|r| {
                r.passed && r.contradictions.is_empty() && r.results[0].cache_hit
            })
        );

        fs::write(&ext_flag, "poison\n")?;
        let bad = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                gate: Some(String::from("shadow-g")),
                verdict_shadow: true,
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(bad.as_ref().is_ok_and(|r| {
            !r.passed
                && r.contradictions.len() == 1
                && r.contradictions[0].contains("CONTRADICTION:")
                && r.format_text().contains("CONTRADICTION:")
        }));
        let narrowed_rep = super::DaemonCheckReport {
            passed: true,
            total_ms: 1,
            cache_hits: 0,
            cache_misses: 1,
            results: vec![super::DaemonGateResult {
                name: String::from("fmt"),
                tier: String::from("0"),
                command: String::from("cargo fmt --check"),
                passed: true,
                exit_code: 0,
                duration_ms: 1,
                over_ceiling: false,
                cache_hit: false,
                narrowed: true,
                blocked_by: None,
                stdout: String::new(),
                stderr: String::new(),
            }],
            ceiling_warnings: Vec::new(),
            contradictions: Vec::new(),
        };
        assert!(narrowed_rep.format_text().contains("[narrowed]"));

        let blocked_rep = super::DaemonCheckReport {
            passed: false,
            total_ms: 5,
            cache_hits: 0,
            cache_misses: 1,
            results: vec![
                super::DaemonGateResult {
                    name: String::from("clippy"),
                    tier: String::from("0"),
                    command: String::from("cargo clippy"),
                    passed: false,
                    exit_code: 1,
                    duration_ms: 5,
                    over_ceiling: false,
                    cache_hit: false,
                    narrowed: false,
                    blocked_by: None,
                    stdout: String::new(),
                    stderr: String::from("error[E0308]: bad\n  --> src/lib.rs:9:1\n"),
                },
                super::DaemonGateResult {
                    name: String::from("lint"),
                    tier: String::from("0"),
                    command: String::from("cat .ratchet/tier0-rust.ok"),
                    passed: false,
                    exit_code: 0,
                    duration_ms: 0,
                    over_ceiling: false,
                    cache_hit: false,
                    narrowed: false,
                    blocked_by: Some(String::from("clippy")),
                    stdout: String::new(),
                    stderr: String::new(),
                },
            ],
            ceiling_warnings: Vec::new(),
            contradictions: Vec::new(),
        };
        let rt = super::DaemonCheckReport::from_json_value(&blocked_rep.to_json_value());
        assert_eq!(
            rt.as_ref()
                .and_then(|r| r.results.get(1))
                .and_then(|g| g.blocked_by.as_deref()),
            Some("clippy")
        );
        let dtxt = blocked_rep.format_text();
        assert!(dtxt.contains("  gate: clippy"));
        assert!(dtxt.contains("[BLOCKED] tier 0 lint (blocked_by: clippy)"));
        assert!(!dtxt.contains("  stderr:"));
        assert!(
            blocked_rep
                .format_text_with_verbose(true)
                .contains("  stderr:")
        );

        let dep_dir = temp_repo("daemon-blocked-by");
        let dep_sock = dep_dir.join(".ratchet/ratchetd.sock");
        let _ = fs::write(
            dep_dir.join("ratchet.toml"),
            "[project]\nname = \"dep\"\nschema_version = 1\n[[gate]]\nname = \"clippy\"\ntier = \"0\"\ncommand = \"false\"\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"echo ok\"\ndepends_on = [\"clippy\"]\n",
        );
        let dep_handle = start_daemon_background(DaemonConfig {
            repo_root: dep_dir.clone(),
            socket_path: dep_sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;
        let dep_rep = check_via_daemon(
            &dep_sock,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                stream: false,
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(dep_rep.as_ref().is_ok_and(|r| {
            !r.passed
                && r.results
                    .iter()
                    .any(|g| g.name == "lint" && g.blocked_by.as_deref() == Some("clippy"))
        }));
        dep_handle.stop();
        let _ = fs::remove_dir_all(&dep_dir);

        let recheck = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                gate: Some(String::from("shadow-g")),
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(recheck.as_ref().is_ok_and(|r| {
            !r.passed && r.contradictions.is_empty() && !r.results[0].cache_hit
        }));

        handle.stop();
        let _ = fs::remove_dir_all(&flag_dir);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn concurrent_ping_and_status_do_not_block_behind_running_gate()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("concurrent-ping");
        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"conc\"\nschema_version = 1\n[[gate]]\nname = \"slow\"\ntier = \"0\"\ncommand = \"sleep 0.45 && echo done\"\n",
        );
        let sock = dir.join(".ratchet/conc.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            watch: false,
        })?;
        let sock_bg = sock.clone();
        let check_thread = thread::spawn(move || {
            check_via_daemon(
                &sock_bg,
                &DaemonCheckRequest {
                    gate: Some(String::from("slow")),
                    ..DaemonCheckRequest::default()
                },
                &mut noop_chunk,
            )
        });
        thread::sleep(Duration::from_millis(80));
        let t0 = Instant::now();
        let pid = ping(&sock)?;
        let ping_ms = t0.elapsed().as_millis();
        let t1 = Instant::now();
        let st = query_status(&sock)?;
        let status_ms = t1.elapsed().as_millis();
        assert!(pid > 0);
        assert!(st.running);
        assert!(ping_ms < 200, "ping blocked: {ping_ms}ms");
        assert!(status_ms < 200, "status blocked: {status_ms}ms");
        let check_res = check_thread.join();
        assert!(check_res.is_ok_and(|r| r.is_ok_and(|rep| rep.passed)));
        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn notify_cancels_superseded_prewarm_and_converges_on_latest_generation()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("cancel-prewarm");
        let started = dir.join(".ratchet/gen1-started");
        let gen1_done = dir.join(".ratchet/gen1-done");
        write_file(&dir, "src/a.rs", "pub fn a() -> i32 { 1 }\n");
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"cancel\"\nschema_version = 1\n[[gate]]\nname = \"slow-pre\"\ntier = \"0\"\ncommand = \"if [ ! -f '{}' ]; then echo go > '{}'; sleep 1.5; echo done > '{}'; else echo fast; fi\"\n",
                started.display(),
                started.display(),
                gen1_done.display(),
            ),
        );
        let sock = dir.join(".ratchet/cancel.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: 20,
            watch: false,
        })?;
        let g1 = super::send_edit_notify_to_socket(&sock, &[String::from("src/a.rs")]);
        assert_eq!(g1, Some(1));
        for _ in 0..40 {
            if started.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(started.exists());
        let g2 = super::send_edit_notify_to_socket(&sock, &[String::from("src/a.rs")]);
        assert_eq!(g2, Some(2));
        for _ in 0..40 {
            if query_status(&sock).is_ok_and(|s| s.prewarmed >= 1) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !gen1_done.exists(),
            "superseded generation 1 was not cancelled"
        );
        assert!(query_status(&sock).is_ok_and(|s| s.prewarmed >= 1));
        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn daemon_tier0_barrier_speculative_t1_and_expanded_narrowing()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("dag-and-narrow");
        let t1_ran = dir.join(".ratchet/t1-ran");
        write_file(
            &dir,
            "crates/a/Cargo.toml",
            "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\n",
        );
        write_file(&dir, "crates/a/src/lib.rs", "pub fn a() {}\n");
        write_file(&dir, "py/test_mod.py", "def test_ok(): pass\n");
        write_file(&dir, "web/tsconfig.json", "{}\n");
        write_file(&dir, "web/app.ts", "export const x = 1;\n");
        write_file(&dir, "go/pkg/a.go", "package pkg\n");
        write_file(
            &dir,
            "ratchet.toml",
            &format!(
                "[project]\nname = \"dag\"\nschema_version = 1\n[[gate]]\nname = \"t0\"\ntier = \"0\"\ncommand = \"if [ -f .ratchet/fail-t0 ]; then exit 1; else echo ok; fi\"\n[[gate]]\nname = \"t1\"\ntier = \"1\"\npaths = [\"crates/a/**\"]\ncommand = \"echo ran > '{}'\"\n",
                t1_ran.display()
            ),
        );
        let sock = dir.join(".ratchet/dag.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: 20,
            watch: false,
        })?;
        write_file(&dir, ".ratchet/fail-t0", "1");
        let blocked = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                tiers: vec![String::from("0"), String::from("1")],
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(blocked.is_ok_and(|r| !r.passed && r.results.len() == 1));
        assert!(!t1_ran.exists(), "Tier 1 ran despite Tier 0 failure");

        let _ = fs::remove_file(dir.join(".ratchet/fail-t0"));
        let g = super::send_edit_notify_to_socket(&sock, &[String::from("crates/a/src/lib.rs")]);
        assert!(g.is_some());
        for _ in 0..40 {
            if t1_ran.exists() && query_status(&sock).is_ok_and(|s| s.prewarmed >= 2) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            t1_ran.exists(),
            "scoped Tier 1 should prewarm after Tier 0 passes"
        );
        handle.stop();

        let fake_bin = dir.join("fake-bin");
        let _ = fs::create_dir_all(&fake_bin);
        for tool in ["cargo", "ruff", "pytest", "vitest", "tsc", "go", "uv"] {
            let p = fake_bin.join(tool);
            let _ = fs::write(&p, "#!/bin/sh\necho ok\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
            }
        }
        let local_bin = dir.join("node_modules/.bin");
        let _ = fs::create_dir_all(&local_bin);
        for tool in ["vitest", "tsc"] {
            let p = local_bin.join(tool);
            let _ = fs::write(&p, "#!/bin/sh\necho ok\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
            }
        }
        let prev_path = std::env::var_os("PATH");
        assert!(
            matches!(
                super::plan_dirty_command(
                    "cargo clippy --workspace --all-targets",
                    &dir,
                    &[String::from("crates/a/src/lib.rs")],
                ),
                DirtyCommandPlan::Direct { narrowed: true, ref args, .. }
                    if args.iter().any(|a| a == "-p") && args.iter().any(|a| a == "pkg-a")
            ),
            "expected narrowed cargo clippy"
        );
        assert!(matches!(
            super::plan_dirty_command(
                "cargo nextest run --workspace",
                &dir,
                &[String::from("crates/a/src/lib.rs")],
            ),
            DirtyCommandPlan::Direct { narrowed: true, .. }
        ));
        assert!(matches!(
            super::plan_dirty_command("pnpm exec vitest run", &dir, &[String::from("web/app.ts")],),
            DirtyCommandPlan::Direct { narrowed: true, .. }
        ));
        assert!(matches!(
            super::plan_dirty_command(
                "pnpm exec tsc --noEmit",
                &dir,
                &[String::from("web/app.ts")],
            ),
            DirtyCommandPlan::Direct { narrowed: true, .. }
        ));
        let _ = prev_path;
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn stale_generation_prewarm_returns_immediately() {
        let dir = temp_repo("stale-gen");
        let st = Arc::new(Mutex::new(DaemonState::new(
            dir.clone(),
            dir.join(".ratchet/s.sock"),
        )));
        let gen_counter = std::sync::atomic::AtomicU64::new(5);
        super::protocol::prewarm_affected_gates_for_gen(&st, &[], &gen_counter, 4);
        assert!(query_status(&dir.join(".ratchet/s.sock")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_check_honors_shadow_mode_opt_in() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("shadow-mode");
        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"sd\"\nschema_version = 1\n[opt_ins]\nshadow_mode = true\n[[gate]]\nname = \"fail-t0\"\ntier = \"0\"\ncommand = \"exit 1\"\n",
        );
        let sock = dir.join(".ratchet/shadow.sock");
        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: 20,
            watch: false,
        })?;
        let rep = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                ..DaemonCheckRequest::default()
            },
            &mut noop_chunk,
        );
        assert!(rep.is_ok_and(|r| {
            r.passed
                && !r.results[0].passed
                && r.ceiling_warnings
                    .iter()
                    .any(|w| w.contains("shadow_mode:"))
        }));
        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
