use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::CONFIG_FILENAME;
use crate::git::{git_dirs, read_head};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandExecutor;
use crate::telemetry::parse_timestamp_str;
use crate::toml::{TomlValue, parse_toml};

pub const FLEET_CONFIG_FILENAME: &str = "fleet.toml";
const MAX_SCAN_DEPTH: usize = 3;
const SLOW_GATE_THRESHOLD_S: f64 = 30.0;
const RECENT_TIMING_WINDOW_S: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FleetError {
    Io(String),
    InvalidConfig(String),
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "fleet I/O error: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid fleet config: {msg}"),
        }
    }
}

impl std::error::Error for FleetError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostConfig {
    pub alias: String,
    pub roots: Vec<String>,
    pub ratchet_bin: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetConfig {
    pub local_roots: Vec<PathBuf>,
    pub hosts: Vec<SshHostConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetScanOptions {
    pub local_roots: Vec<PathBuf>,
    pub hosts: Vec<SshHostConfig>,
    pub versions_dir: PathBuf,
    pub installed_version: String,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFleetStatus {
    pub name: String,
    pub path: String,
    pub is_worktree: bool,
    pub branch: String,
    pub installed_version: String,
    pub pinned_version: Option<String>,
    pub pin_drift: bool,
    pub broken_pin_cache: bool,
    pub owed_count: usize,
    pub recent_failed_gates: Vec<String>,
    pub recent_slow_gates: Vec<String>,
    pub active_locks: Vec<String>,
    pub healthy: bool,
}

impl RepoFleetStatus {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("name"), JsonValue::Str(self.name.clone())),
            (String::from("path"), JsonValue::Str(self.path.clone())),
            (
                String::from("is_worktree"),
                JsonValue::Bool(self.is_worktree),
            ),
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (
                String::from("installed_version"),
                JsonValue::Str(self.installed_version.clone()),
            ),
            (
                String::from("pinned_version"),
                self.pinned_version
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (String::from("pin_drift"), JsonValue::Bool(self.pin_drift)),
            (
                String::from("broken_pin_cache"),
                JsonValue::Bool(self.broken_pin_cache),
            ),
            (
                String::from("owed_count"),
                JsonValue::U64(self.owed_count as u64),
            ),
            (
                String::from("recent_failed_gates"),
                JsonValue::Array(
                    self.recent_failed_gates
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("recent_slow_gates"),
                JsonValue::Array(
                    self.recent_slow_gates
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("active_locks"),
                JsonValue::Array(
                    self.active_locks
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (String::from("healthy"), JsonValue::Bool(self.healthy)),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFleetStatus {
    pub host: String,
    pub reachable: bool,
    pub error: Option<String>,
    pub repos: Vec<RepoFleetStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetReport {
    pub installed_version: String,
    pub local_repos: Vec<RepoFleetStatus>,
    pub remote_hosts: Vec<HostFleetStatus>,
    pub total_repos: usize,
    pub unhealthy_repos: usize,
    pub unreachable_hosts: usize,
}

impl FleetReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let locals = self
            .local_repos
            .iter()
            .map(RepoFleetStatus::to_json_value)
            .collect();
        let remotes = self
            .remote_hosts
            .iter()
            .map(|h| {
                JsonValue::Object(vec![
                    (String::from("host"), JsonValue::Str(h.host.clone())),
                    (String::from("reachable"), JsonValue::Bool(h.reachable)),
                    (
                        String::from("error"),
                        h.error
                            .as_ref()
                            .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
                    ),
                    (
                        String::from("repos"),
                        JsonValue::Array(
                            h.repos.iter().map(RepoFleetStatus::to_json_value).collect(),
                        ),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (
                String::from("installed_version"),
                JsonValue::Str(self.installed_version.clone()),
            ),
            (String::from("local_repos"), JsonValue::Array(locals)),
            (String::from("remote_hosts"), JsonValue::Array(remotes)),
            (
                String::from("total_repos"),
                JsonValue::U64(self.total_repos as u64),
            ),
            (
                String::from("unhealthy_repos"),
                JsonValue::U64(self.unhealthy_repos as u64),
            ),
            (
                String::from("unreachable_hosts"),
                JsonValue::U64(self.unreachable_hosts as u64),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Ratchet Fleet (installed={}, repos={}, unhealthy={}, unreachable_hosts={})",
            self.installed_version, self.total_repos, self.unhealthy_repos, self.unreachable_hosts
        );
        if self.local_repos.is_empty() {
            let _ = writeln!(out, "  local: no adopted repositories found");
        } else {
            for repo in &self.local_repos {
                write_repo_line(&mut out, "local", repo);
            }
        }
        for host in &self.remote_hosts {
            if !host.reachable {
                let reason = host.error.as_deref().unwrap_or("unreachable");
                let _ = writeln!(out, "  [ERR] host={} error={reason}", host.host);
                continue;
            }
            if host.repos.is_empty() {
                let _ = writeln!(out, "  [OK]  host={} no adopted repositories", host.host);
            } else {
                for repo in &host.repos {
                    write_repo_line(&mut out, &host.host, repo);
                }
            }
        }
        out
    }
}

fn write_repo_line(out: &mut String, host_label: &str, repo: &RepoFleetStatus) {
    let status = if repo.healthy { "OK" } else { "WARN" };
    let pin = repo.pinned_version.as_deref().unwrap_or("unpinned");
    let kind = if repo.is_worktree { "worktree" } else { "repo" };
    let _ = write!(
        out,
        "  [{status}] host={host_label} {kind}={} branch={} pin={pin}",
        repo.name, repo.branch
    );
    if repo.pin_drift {
        let _ = write!(out, " pin-drift");
    }
    if repo.broken_pin_cache {
        let _ = write!(out, " broken-pin-cache");
    }
    if repo.owed_count > 0 {
        let _ = write!(out, " owed={}", repo.owed_count);
    }
    if !repo.recent_failed_gates.is_empty() {
        let _ = write!(out, " failed={}", repo.recent_failed_gates.join(","));
    }
    if !repo.recent_slow_gates.is_empty() {
        let _ = write!(out, " slow={}", repo.recent_slow_gates.join(","));
    }
    if !repo.active_locks.is_empty() {
        let _ = write!(out, " locks={}", repo.active_locks.join(","));
    }
    out.push('\n');
}

#[must_use]
pub fn resolve_ratchet_home_subpath(
    env_override: Option<&str>,
    home: Option<&str>,
    subpath: &str,
) -> PathBuf {
    if let Some(dir) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join(".ratchet").join(subpath);
    }
    PathBuf::from(".ratchet").join(subpath)
}

#[must_use]
pub fn default_fleet_config_path() -> PathBuf {
    let env_path = std::env::var("RATCHET_FLEET_CONFIG").ok();
    let home = std::env::var("HOME").ok();
    resolve_ratchet_home_subpath(env_path.as_deref(), home.as_deref(), FLEET_CONFIG_FILENAME)
}

#[must_use]
pub fn default_versions_dir() -> PathBuf {
    let env_dir = std::env::var("RATCHET_VERSIONS_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_ratchet_home_subpath(env_dir.as_deref(), home.as_deref(), "versions")
}

fn resolve_bin_cache_dir(
    versions_dir: &Path,
    env_override: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    if let Some(dir) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if versions_dir.file_name().and_then(|s| s.to_str()) == Some("versions")
        && let Some(parent) = versions_dir.parent()
    {
        return parent.join("bin");
    }
    resolve_ratchet_home_subpath(None, home, "bin")
}

fn default_bin_cache_dir(versions_dir: &Path) -> PathBuf {
    let env_dir = std::env::var("RATCHET_BIN_CACHE_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_bin_cache_dir(versions_dir, env_dir.as_deref(), home.as_deref())
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_fleet_config(text: &str) -> Result<FleetConfig, FleetError> {
    let root = parse_toml(text).map_err(|e| FleetError::InvalidConfig(e.to_string()))?;
    let mut cfg = FleetConfig::default();
    if let Some(local) = root.get("local")
        && let Some(raw_roots) = local.get("roots")
    {
        let roots = raw_roots.as_string_list().ok_or_else(|| {
            FleetError::InvalidConfig(String::from("[local].roots must be a list of strings"))
        })?;
        cfg.local_roots = roots.into_iter().map(PathBuf::from).collect();
    }
    if let Some(raw_hosts) = root.get("host") {
        let items = raw_hosts.as_array().ok_or_else(|| {
            FleetError::InvalidConfig(String::from("[[host]] must be an array of tables"))
        })?;
        for item in items {
            let alias = item
                .get("alias")
                .or_else(|| item.get("name"))
                .and_then(TomlValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    FleetError::InvalidConfig(String::from("[[host]] entry missing alias"))
                })?;
            let roots = match item.get("roots") {
                None => Vec::new(),
                Some(v) => v.as_string_list().ok_or_else(|| {
                    FleetError::InvalidConfig(format!(
                        "host '{alias}' roots must be a list of strings"
                    ))
                })?,
            };
            let ratchet_bin = item
                .get("ratchet_bin")
                .and_then(TomlValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            cfg.hosts.push(SshHostConfig {
                alias: alias.to_owned(),
                roots,
                ratchet_bin,
            });
        }
    }
    Ok(cfg)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_fleet_config(path: &Path) -> Result<FleetConfig, FleetError> {
    if !path.exists() {
        return Ok(FleetConfig::default());
    }
    let text = fs::read_to_string(path).map_err(|e| FleetError::Io(e.to_string()))?;
    parse_fleet_config(&text)
}

fn is_adopted_repo(dir: &Path) -> bool {
    dir.join(CONFIG_FILENAME).is_file()
        || dir.join("docs/process/binding.md").is_file()
        || dir.join("guards/manifest.toml").is_file()
}

fn should_skip_dir(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | ".venv"
            | "__pycache__"
            | ".ratchet"
            | ".grok"
            | ".claude"
            | ".gemini"
            | ".codex"
            | "installed-plugins"
    ) {
        return true;
    }
    name == "cache"
        && path
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            == Some("plugins")
}

fn walk_for_repos(dir: &Path, depth: usize, found: &mut BTreeSet<PathBuf>) {
    if should_skip_dir(dir) {
        return;
    }
    if is_adopted_repo(dir) {
        found.insert(dir.to_path_buf());
        return;
    }
    if depth >= MAX_SCAN_DEPTH {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        children.sort();
        for child in children {
            walk_for_repos(&child, depth + 1, found);
        }
    }
}

#[must_use]
pub fn discover_repos(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    for root in roots {
        walk_for_repos(root, 0, &mut found);
    }
    found.into_iter().collect()
}

fn parse_pin_from_binding(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("- Ratchet plugin:")
            && let Some(ver) = rest.split_whitespace().next()
        {
            return Some(ver.to_owned());
        }
    }
    None
}

fn read_repo_name_and_pin(repo_root: &Path) -> (String, Option<String>) {
    let fallback_name = repo_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("repo")
        .to_owned();
    let mut name = fallback_name;
    let mut pin: Option<String> = None;

    if let Ok(toml_text) = fs::read_to_string(repo_root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&toml_text)
        && let Some(project) = parsed.get("project")
    {
        if let Some(proj_name) = project
            .get("name")
            .and_then(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            proj_name.clone_into(&mut name);
        }
        pin = project
            .get("pin")
            .or_else(|| project.get("ratchet_version"))
            .and_then(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if pin.is_none()
        && let Ok(binding) = fs::read_to_string(repo_root.join("docs/process/binding.md"))
    {
        pin = parse_pin_from_binding(&binding);
    }
    (name, pin)
}

fn count_owed(repo_root: &Path) -> usize {
    let Ok(text) = fs::read_to_string(repo_root.join("quality/owed.toml")) else {
        return 0;
    };
    let Ok(parsed) = parse_toml(&text) else {
        return 0;
    };
    let owed_len = parsed
        .get("owed")
        .and_then(TomlValue::as_array)
        .map_or(0, <[TomlValue]>::len);
    let item_len = parsed
        .get("item")
        .and_then(TomlValue::as_array)
        .map_or(0, <[TomlValue]>::len);
    owed_len + item_len
}

fn extract_entry_ts(val: &JsonValue) -> u64 {
    ["ts", "at"]
        .into_iter()
        .find_map(|key| match val.get(key)? {
            JsonValue::Str(s) => parse_timestamp_str(s),
            other => other.as_u64(),
        })
        .unwrap_or(0)
}

fn push_timing_entries(
    path: &Path,
    from_telemetry: bool,
    seq: &mut usize,
    entries: &mut Vec<(u64, usize, String, bool, bool)>,
) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = parse_json(trimmed) else {
            continue;
        };
        if from_telemetry && val.get("kind").and_then(JsonValue::as_str) != Some("gate_run") {
            continue;
        }
        let key_field = if from_telemetry { "gate" } else { "key" };
        let Some(key) = val
            .get(key_field)
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let status = val.get("status").and_then(JsonValue::as_str).unwrap_or("");
        let exit_code = val.get("exit").and_then(JsonValue::as_i64).unwrap_or(0);
        let caught_defect = val
            .get("caught_defect")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let failed = matches!(status, "fail" | "failed") || exit_code != 0 || caught_defect;
        let dur_field = if from_telemetry {
            "duration_s"
        } else {
            "seconds"
        };
        let seconds = val
            .get(dur_field)
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0);
        let ceiling = val.get("ceiling").and_then(JsonValue::as_f64);
        let over_ceiling = ceiling.is_some_and(|c| seconds > c);
        let slow = status == "over" || over_ceiling || seconds >= SLOW_GATE_THRESHOLD_S;
        let ts = extract_entry_ts(&val);
        entries.push((ts, *seq, key.to_owned(), failed, slow));
        *seq += 1;
    }
}

fn inspect_recent_timing(repo_root: &Path) -> (Vec<String>, Vec<String>) {
    let mut entries = Vec::new();
    let mut seq = 0;
    push_timing_entries(
        &repo_root.join(".ratchet/timing.jsonl"),
        false,
        &mut seq,
        &mut entries,
    );
    push_timing_entries(
        &repo_root.join(".ratchet/telemetry.jsonl"),
        true,
        &mut seq,
        &mut entries,
    );
    let max_ts = entries.iter().map(|(ts, ..)| *ts).max().unwrap_or(0);
    entries.sort_by_key(|(ts, idx, ..)| (*ts, *idx));
    let mut latest_failed: BTreeMap<String, bool> = BTreeMap::new();
    let mut slow_gates: BTreeSet<String> = BTreeSet::new();
    for (ts, _, key, failed, slow) in entries {
        if ts > 0 && max_ts.saturating_sub(ts) > RECENT_TIMING_WINDOW_S {
            continue;
        }
        latest_failed.insert(key.clone(), failed);
        if slow {
            slow_gates.insert(key);
        }
    }
    let failed: Vec<String> = latest_failed
        .into_iter()
        .filter_map(|(gate, is_failed)| is_failed.then_some(gate))
        .collect();
    (failed, slow_gates.into_iter().collect())
}

#[cfg(target_os = "linux")]
fn is_pid_alive(pid: u32) -> bool {
    pid > 0 && Path::new(&format!("/proc/{pid}")).is_dir()
}

#[cfg(not(target_os = "linux"))]
fn is_pid_alive(pid: u32) -> bool {
    pid > 0
        && std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
}

pub(crate) fn pid_file_is_alive(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| raw.split_whitespace().next()?.parse::<u32>().ok())
        .is_some_and(is_pid_alive)
}

fn inspect_active_locks(repo_root: &Path) -> Vec<String> {
    let state_dir = repo_root.join(".ratchet");
    let Ok(entries) = fs::read_dir(&state_dir) else {
        return Vec::new();
    };
    let mut locks = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "ratchetd.pid" {
            if !pid_file_is_alive(&entry.path()) {
                locks.push(String::from("ratchetd.pid (stale)"));
            }
        } else if is_lock_marker(&name) {
            locks.push(name);
        }
    }
    if let Ok(report_entries) = fs::read_dir(state_dir.join("reports")) {
        for entry in report_entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
                && !pid_file_is_alive(&entry.path())
            {
                locks.push(format!("reports/{name} (stale)"));
            }
        }
    }
    locks.sort();
    locks
}

fn is_lock_marker(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(lower.as_str(), "lock" | "in_use" | ".in_use" | "session")
        || Path::new(&lower)
            .extension()
            .is_some_and(|ext| matches!(ext.to_str(), Some("lock" | "pid" | "session")))
}

#[must_use]
pub fn scan_local_repo(
    repo_root: &Path,
    versions_dir: &Path,
    installed_version: &str,
) -> RepoFleetStatus {
    let (name, pinned_version) = read_repo_name_and_pin(repo_root);
    let is_worktree = repo_root.join(".git").is_file();
    let branch = git_dirs(repo_root)
        .and_then(|dirs| read_head(&dirs.git_dir))
        .and_then(|head| head.branch().map(str::to_owned))
        .unwrap_or_else(|| String::from("unknown"));
    let pin_drift = pinned_version
        .as_deref()
        .is_some_and(|p| p != installed_version);
    let bin_cache_dir = default_bin_cache_dir(versions_dir);
    let broken_pin_cache = pinned_version.as_deref().is_some_and(|p| {
        p != installed_version && !versions_dir.join(p).is_dir() && !bin_cache_dir.join(p).is_dir()
    });
    let owed_count = count_owed(repo_root);
    let (recent_failed_gates, recent_slow_gates) = inspect_recent_timing(repo_root);
    let active_locks = inspect_active_locks(repo_root);
    let healthy =
        !pin_drift && !broken_pin_cache && owed_count == 0 && recent_failed_gates.is_empty();
    RepoFleetStatus {
        name,
        path: repo_root.to_string_lossy().into_owned(),
        is_worktree,
        branch,
        installed_version: installed_version.to_owned(),
        pinned_version,
        pin_drift,
        broken_pin_cache,
        owed_count,
        recent_failed_gates,
        recent_slow_gates,
        active_locks,
        healthy,
    }
}

fn shell_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn build_remote_command(host: &SshHostConfig) -> String {
    let bin = host.ratchet_bin.as_deref().unwrap_or("ratchet");
    let mut cmd = format!("{bin} fleet --json");
    for root in &host.roots {
        let _ = write!(cmd, " --root {}", shell_quote(root));
    }
    cmd
}

fn json_str_list(obj: &JsonValue, key: &str) -> Vec<String> {
    obj.get(key)
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_remote_repo(item: &JsonValue) -> Option<RepoFleetStatus> {
    let name = item.get("name").and_then(JsonValue::as_str)?.to_owned();
    let path = item.get("path").and_then(JsonValue::as_str)?.to_owned();
    Some(RepoFleetStatus {
        name,
        path,
        is_worktree: item
            .get("is_worktree")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        branch: item
            .get("branch")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        installed_version: item
            .get("installed_version")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        pinned_version: item
            .get("pinned_version")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
        pin_drift: item
            .get("pin_drift")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        broken_pin_cache: item
            .get("broken_pin_cache")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        owed_count: usize::try_from(
            item.get("owed_count")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
        )
        .unwrap_or(0),
        recent_failed_gates: json_str_list(item, "recent_failed_gates"),
        recent_slow_gates: json_str_list(item, "recent_slow_gates"),
        active_locks: json_str_list(item, "active_locks"),
        healthy: item
            .get("healthy")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true),
    })
}

#[must_use]
pub fn scan_remote_host(
    host: &SshHostConfig,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> HostFleetStatus {
    let remote_cmd = build_remote_command(host);
    let output = executor.run_program(
        "ssh",
        &[
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            &host.alias,
            &remote_cmd,
        ],
        cwd,
    );
    if output.exit_code != 0 {
        let detail = if output.stderr.trim().is_empty() {
            format!("ssh exited with code {}", output.exit_code)
        } else {
            output.stderr.trim().to_owned()
        };
        return HostFleetStatus {
            host: host.alias.clone(),
            reachable: false,
            error: Some(detail),
            repos: Vec::new(),
        };
    }
    let parsed = match parse_json(&output.stdout) {
        Ok(val) => val,
        Err(err) => {
            return HostFleetStatus {
                host: host.alias.clone(),
                reachable: false,
                error: Some(format!("invalid remote JSON: {err}")),
                repos: Vec::new(),
            };
        }
    };
    let Some(items) = parsed
        .get("local_repos")
        .or_else(|| parsed.get("repos"))
        .and_then(JsonValue::as_array)
    else {
        return HostFleetStatus {
            host: host.alias.clone(),
            reachable: false,
            error: Some(String::from("remote JSON missing local_repos array")),
            repos: Vec::new(),
        };
    };
    let repos: Vec<RepoFleetStatus> = items.iter().filter_map(parse_remote_repo).collect();
    HostFleetStatus {
        host: host.alias.clone(),
        reachable: true,
        error: None,
        repos,
    }
}

#[must_use]
pub fn scan_fleet(
    options: &FleetScanOptions,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> FleetReport {
    let discovered = discover_repos(&options.local_roots);
    let local_repos: Vec<RepoFleetStatus> = discovered
        .iter()
        .map(|repo| scan_local_repo(repo, &options.versions_dir, &options.installed_version))
        .collect();
    let remote_hosts: Vec<HostFleetStatus> = options
        .hosts
        .iter()
        .map(|host| scan_remote_host(host, cwd, executor))
        .collect();
    let remote_repo_count: usize = remote_hosts.iter().map(|h| h.repos.len()).sum();
    let total_repos = local_repos.len() + remote_repo_count;
    let local_unhealthy = local_repos.iter().filter(|r| !r.healthy).count();
    let remote_unhealthy: usize = remote_hosts
        .iter()
        .flat_map(|h| h.repos.iter())
        .filter(|r| !r.healthy)
        .count();
    let unreachable_hosts = remote_hosts.iter().filter(|h| !h.reachable).count();
    FleetReport {
        installed_version: options.installed_version.clone(),
        local_repos,
        remote_hosts,
        total_repos,
        unhealthy_repos: local_unhealthy + remote_unhealthy,
        unreachable_hosts,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        FleetError, FleetScanOptions, SshHostConfig, default_fleet_config_path,
        default_versions_dir, discover_repos, load_fleet_config, parse_fleet_config,
        resolve_ratchet_home_subpath, scan_fleet,
    };

    struct RecordingSshExecutor {
        calls: RefCell<Vec<Vec<String>>>,
        responses: Vec<(&'static str, CommandOutput)>,
    }

    impl CommandExecutor for RecordingSshExecutor {
        fn run_shell(&self, command: &str, cwd: &Path) -> CommandOutput {
            self.run_program("sh", &["-c", command], cwd)
        }

        fn run_program(&self, program: &str, args: &[&str], _cwd: &Path) -> CommandOutput {
            let mut recorded = vec![program.to_owned()];
            recorded.extend(args.iter().map(|s| (*s).to_owned()));
            self.calls.borrow_mut().push(recorded);
            for (alias, response) in &self.responses {
                if args.contains(alias) {
                    return response.clone();
                }
            }
            CommandOutput {
                exit_code: 255,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-fleet-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn resolves_paths_and_parses_fleet_config() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            resolve_ratchet_home_subpath(Some("/etc/fleet.toml"), Some("/home/u"), "fleet.toml"),
            PathBuf::from("/etc/fleet.toml")
        );
        assert_eq!(
            resolve_ratchet_home_subpath(Some(" "), Some("/home/u"), "versions"),
            PathBuf::from("/home/u/.ratchet/versions")
        );
        assert_eq!(
            resolve_ratchet_home_subpath(None, None, "fleet.toml"),
            PathBuf::from(".ratchet/fleet.toml")
        );
        assert!(!default_fleet_config_path().as_os_str().is_empty());
        assert!(!default_versions_dir().as_os_str().is_empty());

        let dir = temp_dir("cfg");
        let missing = dir.join("missing.toml");
        assert_eq!(load_fleet_config(&missing)?.local_roots.len(), 0);

        let cfg_path = dir.join("fleet.toml");
        let _ = fs::write(
            &cfg_path,
            "[local]\nroots = [\"/ws/a\", \"/ws/b\"]\n\n\
             [[host]]\nalias = \"box1\"\nroots = [\"/srv/code\"]\nratchet_bin = \"/usr/local/bin/ratchet\"\n\n\
             [[host]]\nname = \"box2\"\n",
        );
        let parsed = load_fleet_config(&cfg_path)?;
        assert_eq!(parsed.local_roots.len(), 2);
        assert_eq!(parsed.hosts.len(), 2);
        assert_eq!(parsed.hosts[0].alias, "box1");
        assert_eq!(parsed.hosts[0].roots, vec![String::from("/srv/code")]);
        assert_eq!(
            parsed.hosts[0].ratchet_bin.as_deref(),
            Some("/usr/local/bin/ratchet")
        );
        assert_eq!(parsed.hosts[1].alias, "box2");
        assert_eq!(
            parse_fleet_config("[local]\nroots = [\"/only-local\"]\n")?
                .hosts
                .len(),
            0
        );

        let dir_as_cfg = dir.join("subdir");
        let _ = fs::create_dir_all(&dir_as_cfg);
        assert!(matches!(
            load_fleet_config(&dir_as_cfg),
            Err(FleetError::Io(_))
        ));

        for bad in [
            "broken = [\n",
            "[local]\nroots = \"not-a-list\"\n",
            "host = \"not-array\"\n",
            "[[host]]\nroots = [\"/a\"]\n",
            "[[host]]\nalias = \"x\"\nroots = 123\n",
        ] {
            assert!(parse_fleet_config(bad).is_err(), "expected error for {bad}");
        }
        assert_ne!(
            FleetError::InvalidConfig(String::from("bad")).to_string(),
            ""
        );
        assert_ne!(FleetError::Io(String::from("io")).to_string(), "");

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn scans_local_repos_worktrees_pin_drift_owed_timing_and_locks_with_zero_egress() {
        let dir = temp_dir("local");
        let versions = dir.join("versions");
        let _ = fs::create_dir_all(versions.join("0.28.1"));

        let repo_ok = dir.join("ws/alpha");
        let _ = fs::create_dir_all(repo_ok.join(".git"));
        let _ = fs::write(repo_ok.join(".git/HEAD"), "ref: refs/heads/main\n");
        let _ = fs::write(
            repo_ok.join("ratchet.toml"),
            "[project]\nname = \"alpha\"\nschema_version = 1\nratchet_version = \"0.28.1\"\n",
        );

        let repo_bad = dir.join("ws/beta-wt");
        let _ = fs::create_dir_all(repo_bad.join("docs/process"));
        let _ = fs::create_dir_all(repo_bad.join("quality"));
        let _ = fs::create_dir_all(repo_bad.join(".ratchet"));
        let _ = fs::write(
            repo_bad.join(".git"),
            "gitdir: ../alpha/.git/worktrees/beta\n",
        );
        let _ = fs::write(
            repo_bad.join("docs/process/binding.md"),
            "# Binding\n\n- Ratchet plugin: 0.27.0 at 0123456789abcdef0123456789abcdef01234567\n",
        );
        let _ = fs::write(
            repo_bad.join("quality/owed.toml"),
            "[[owed]]\nrule = \"comments\"\npath = \"a.py\"\nproblem = \"p\"\nsince = \"0.27.0\"\n",
        );
        let _ = fs::write(
            repo_bad.join(".ratchet/timing.jsonl"),
            "\nbad-json\n\
             {\"key\":\"\",\"seconds\":1.0}\n\
             {\"key\":\"lint\",\"seconds\":1.2,\"exit\":1,\"status\":\"failed\"}\n\
             {\"key\":\"slow\",\"seconds\":40.0,\"exit\":0,\"status\":\"over\",\"ceiling\":10.0}\n",
        );
        let _ = fs::write(repo_bad.join(".ratchet/drain.lock"), "1234\n");
        let _ = fs::write(repo_bad.join(".ratchet/unrelated.txt"), "ok\n");
        let _ = fs::create_dir_all(dir.join("ws/target/nested"));
        let _ = fs::create_dir_all(dir.join("ws/a/b/c/d/too-deep"));
        let _ = fs::write(
            dir.join("ws/a/b/c/d/too-deep/ratchet.toml"),
            "[project]\nname=\"deep\"\n",
        );

        let exec = RecordingSshExecutor {
            calls: RefCell::new(Vec::new()),
            responses: Vec::new(),
        };
        let report = scan_fleet(
            &FleetScanOptions {
                local_roots: vec![dir.join("ws"), dir.join("missing-root")],
                hosts: Vec::new(),
                versions_dir: versions,
                installed_version: String::from("0.28.1"),
            },
            &dir,
            &exec,
        );
        assert_eq!(exec.calls.borrow().len(), 0);
        assert_eq!(report.total_repos, 2);
        assert_eq!(report.unhealthy_repos, 1);
        assert_eq!(report.unreachable_hosts, 0);

        let alpha = &report.local_repos[0];
        assert_eq!(alpha.name, "alpha");
        assert_eq!(alpha.branch, "main");
        assert!(alpha.healthy && !alpha.is_worktree && !alpha.pin_drift && !alpha.broken_pin_cache);

        let beta = &report.local_repos[1];
        assert_eq!(beta.name, "beta-wt");
        assert!(!beta.healthy && beta.is_worktree && beta.pin_drift && beta.broken_pin_cache);
        assert_eq!(beta.pinned_version.as_deref(), Some("0.27.0"));
        assert_eq!(beta.owed_count, 1);
        assert_eq!(beta.recent_failed_gates, vec![String::from("lint")]);
        assert_eq!(beta.recent_slow_gates, vec![String::from("slow")]);
        assert_eq!(beta.active_locks, vec![String::from("drain.lock")]);

        let text = report.format_text();
        assert!(text.contains("[OK] host=local repo=alpha"));
        assert!(
            text.contains(
                "pin-drift broken-pin-cache owed=1 failed=lint slow=slow locks=drain.lock"
            )
        );
        assert!(report.to_json().contains("\"broken_pin_cache\":true"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_invalid_owed_toml_gracefully() {
        let dir = temp_dir("bad-owed");
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(dir.join("ratchet.toml"), "[project]\nschema_version = 1\n");
        let _ = fs::write(dir.join("docs/process/binding.md"), "# Binding\n");
        let _ = fs::write(dir.join("quality/owed.toml"), "broken = [\n");
        assert_eq!(discover_repos(std::slice::from_ref(&dir)).len(), 1);
        let exec = RecordingSshExecutor {
            calls: RefCell::new(Vec::new()),
            responses: Vec::new(),
        };
        assert_eq!(exec.run_shell("true", &dir).exit_code, 255);
        let single = scan_fleet(
            &FleetScanOptions {
                local_roots: vec![dir.clone()],
                hosts: Vec::new(),
                versions_dir: dir.join("versions"),
                installed_version: String::from("0.28.1"),
            },
            &dir,
            &exec,
        );
        assert_eq!(single.local_repos[0].owed_count, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    fn cmd_out(exit_code: i32, stdout: &str, stderr: &str) -> CommandOutput {
        CommandOutput {
            exit_code,
            stdout: String::from(stdout),
            stderr: String::from(stderr),
            duration_ms: 5,
        }
    }

    fn host_cfg(alias: &str, roots: &[&str], bin: Option<&str>) -> SshHostConfig {
        SshHostConfig {
            alias: String::from(alias),
            roots: roots.iter().map(|s| (*s).to_owned()).collect(),
            ratchet_bin: bin.map(str::to_owned),
        }
    }

    #[test]
    fn isolates_ssh_host_failures_while_reporting_reachable_hosts() {
        let dir = temp_dir("ssh");
        let healthy_json = r#"{"local_repos":[{"name":"remote-app","path":"/srv/remote-app","is_worktree":false,"branch":"main","installed_version":"0.28.1","pinned_version":"0.28.1","pin_drift":false,"broken_pin_cache":false,"owed_count":0,"recent_failed_gates":[],"recent_slow_gates":[],"active_locks":[],"healthy":true},{"bad":true}]}"#;
        let exec = RecordingSshExecutor {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                ("good-box", cmd_out(0, healthy_json, "")),
                ("empty-box", cmd_out(0, r#"{"repos":[]}"#, "")),
                ("dead-box", cmd_out(255, "", "ssh: connect timed out")),
                ("bad-json-box", cmd_out(0, "not-json", "")),
                ("missing-key-box", cmd_out(0, "{}", "")),
            ],
        };
        let report = scan_fleet(
            &FleetScanOptions {
                local_roots: Vec::new(),
                hosts: vec![
                    host_cfg("good-box", &["/srv/work"], None),
                    host_cfg("empty-box", &[], Some("/opt/ratchet")),
                    host_cfg("dead-box", &[], None),
                    host_cfg("silent-dead-box", &[], None),
                    host_cfg("bad-json-box", &[], None),
                    host_cfg("missing-key-box", &[], None),
                ],
                versions_dir: dir.join("versions"),
                installed_version: String::from("0.28.1"),
            },
            &dir,
            &exec,
        );
        assert_eq!(exec.calls.borrow().len(), 6);
        assert_eq!(exec.calls.borrow()[0][0], "ssh");
        assert!(exec.calls.borrow()[0].contains(&String::from("BatchMode=yes")));
        assert!(exec.calls.borrow()[0].contains(&String::from("ConnectTimeout=5")));
        assert_eq!(report.total_repos, 1);
        assert_eq!(report.unreachable_hosts, 4);
        assert!(report.remote_hosts[0].reachable);
        assert_eq!(report.remote_hosts[0].repos[0].name, "remote-app");
        assert!(report.remote_hosts[1].reachable);
        assert_eq!(report.remote_hosts[1].repos.len(), 0);
        assert!(!report.remote_hosts[2].reachable);
        assert!(
            report.remote_hosts[2]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("timed out"))
        );
        assert!(!report.remote_hosts[3].reachable);
        assert!(!report.remote_hosts[4].reachable);
        assert!(!report.remote_hosts[5].reachable);

        let text = report.format_text();
        assert!(text.contains("local: no adopted repositories found"));
        assert!(text.contains("host=good-box repo=remote-app"));
        assert!(text.contains("host=empty-box no adopted repositories"));
        assert!(text.contains("[ERR] host=dead-box"));
        let json = report.to_json();
        assert!(json.contains("\"unreachable_hosts\":4"));
        assert!(json.contains("\"host\":\"good-box\""));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_cache_accepts_installed_version_and_bin_cache_dir() {
        let dir = temp_dir("pin-cache");
        let versions = dir.join("versions");
        let _ = fs::create_dir_all(&versions);
        let _ = fs::create_dir_all(dir.join("bin/0.27.0"));

        let repo_matching = dir.join("ws/matching");
        let _ = fs::create_dir_all(&repo_matching);
        let _ = fs::write(
            repo_matching.join("ratchet.toml"),
            "[project]\nname = \"matching\"\nschema_version = 1\nratchet_version = \"1.0.3\"\n",
        );

        let repo_bin_cached = dir.join("ws/bin-cached");
        let _ = fs::create_dir_all(&repo_bin_cached);
        let _ = fs::write(
            repo_bin_cached.join("ratchet.toml"),
            "[project]\nname = \"bin-cached\"\nschema_version = 1\nratchet_version = \"0.27.0\"\n",
        );

        let repo_missing = dir.join("ws/missing-cache");
        let _ = fs::create_dir_all(&repo_missing);
        let _ = fs::write(
            repo_missing.join("ratchet.toml"),
            "[project]\nname = \"missing-cache\"\nschema_version = 1\nratchet_version = \"0.26.0\"\n",
        );

        let matching = super::scan_local_repo(&repo_matching, &versions, "1.0.3");
        assert!(!matching.broken_pin_cache);
        assert!(!matching.pin_drift);
        assert!(matching.healthy);

        let bin_cached = super::scan_local_repo(&repo_bin_cached, &versions, "1.0.3");
        assert!(!bin_cached.broken_pin_cache);
        assert!(bin_cached.pin_drift);

        let missing = super::scan_local_repo(&repo_missing, &versions, "1.0.3");
        assert!(missing.broken_pin_cache);
        assert!(!missing.healthy);

        assert_eq!(
            super::resolve_bin_cache_dir(&versions, Some("/custom/bin"), Some("/home/u")),
            PathBuf::from("/custom/bin")
        );
        assert_eq!(
            super::resolve_bin_cache_dir(&dir.join("custom-vers"), None, Some("/home/u")),
            PathBuf::from("/home/u/.ratchet/bin")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspects_daemon_pid_liveness_and_stale_report_locks() {
        let dir = temp_dir("locks");
        let versions = dir.join("versions");

        let repo_live = dir.join("live");
        let _ = fs::create_dir_all(repo_live.join(".ratchet/reports"));
        let _ = fs::write(
            repo_live.join("ratchet.toml"),
            "[project]\nname = \"live\"\nschema_version = 1\n",
        );
        let live_pid = std::process::id().to_string();
        let _ = fs::write(
            repo_live.join(".ratchet/ratchetd.pid"),
            format!("{live_pid}\n"),
        );
        let _ = fs::write(
            repo_live.join(".ratchet/reports/tier1-live.lock"),
            format!("{live_pid}\n"),
        );
        let _ = fs::write(repo_live.join(".ratchet/reports/note.txt"), "ok\n");

        let live_status = super::scan_local_repo(&repo_live, &versions, "1.0.3");
        assert_eq!(live_status.active_locks, Vec::<String>::new());

        let repo_stale = dir.join("stale");
        let _ = fs::create_dir_all(repo_stale.join(".ratchet/reports"));
        let _ = fs::write(
            repo_stale.join("ratchet.toml"),
            "[project]\nname = \"stale\"\nschema_version = 1\n",
        );
        let _ = fs::write(repo_stale.join(".ratchet/ratchetd.pid"), "999999999\n");
        let _ = fs::write(repo_stale.join(".ratchet/next.lock"), "1234\n");
        let _ = fs::write(repo_stale.join(".ratchet/reports/tier0-rust-1of1.lock"), "");
        let _ = fs::write(
            repo_stale.join(".ratchet/reports/tier1-dead.lock"),
            "999999999\n",
        );

        let stale_status = super::scan_local_repo(&repo_stale, &versions, "1.0.3");
        assert_eq!(
            stale_status.active_locks,
            vec![
                String::from("next.lock"),
                String::from("ratchetd.pid (stale)"),
                String::from("reports/tier0-rust-1of1.lock (stale)"),
                String::from("reports/tier1-dead.lock (stale)"),
            ]
        );

        let _ = fs::write(repo_stale.join(".ratchet/ratchetd.pid"), "corrupt\n");
        let corrupt_status = super::scan_local_repo(&repo_stale, &versions, "1.0.3");
        assert!(
            corrupt_status
                .active_locks
                .contains(&String::from("ratchetd.pid (stale)"))
        );

        let _ = fs::write(repo_stale.join(".ratchet/ratchetd.pid"), "0\n");
        let zero_status = super::scan_local_repo(&repo_stale, &versions, "1.0.3");
        assert!(
            zero_status
                .active_locks
                .contains(&String::from("ratchetd.pid (stale)"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_failed_and_slow_gates_from_telemetry_jsonl() {
        let dir = temp_dir("telemetry-timing");
        let versions = dir.join("versions");

        let repo_tel = dir.join("tel-only");
        let _ = fs::create_dir_all(repo_tel.join(".ratchet"));
        let _ = fs::write(
            repo_tel.join("ratchet.toml"),
            "[project]\nname = \"tel-only\"\nschema_version = 1\n",
        );
        let _ = fs::write(
            repo_tel.join(".ratchet/telemetry.jsonl"),
            concat!(
                "\nnot-json\n",
                "{\"version\":1,\"ts\":1770000050,\"kind\":\"bite_run\",\"repo\":\"tel-only\",\"gate\":\"ignored\",\"bite\":\"b1\",\"passed\":false,\"duration_s\":1.0}\n",
                "{\"version\":1,\"ts\":1770000060,\"kind\":\"gate_run\",\"repo\":\"tel-only\",\"gate\":\"\",\"status\":\"fail\",\"duration_s\":1.0}\n",
                "{\"version\":1,\"ts\":1770000100,\"kind\":\"gate_run\",\"repo\":\"tel-only\",\"gate\":\"clippy\",\"status\":\"fail\",\"duration_s\":1.5,\"caught_defect\":true}\n",
                "{\"version\":1,\"ts\":1770000150,\"kind\":\"gate_run\",\"repo\":\"tel-only\",\"gate\":\"ceiling-hit\",\"status\":\"pass\",\"duration_s\":12.0,\"ceiling\":10.0,\"caught_defect\":false}\n",
                "{\"version\":1,\"ts\":1770000200,\"kind\":\"gate_run\",\"repo\":\"tel-only\",\"gate\":\"cov\",\"status\":\"pass\",\"duration_s\":35.0,\"caught_defect\":false}\n"
            ),
        );

        let status = super::scan_local_repo(&repo_tel, &versions, "1.0.3");
        assert_eq!(status.recent_failed_gates, vec![String::from("clippy")]);
        assert_eq!(
            status.recent_slow_gates,
            vec![String::from("ceiling-hit"), String::from("cov")]
        );
        assert!(!status.healthy);

        let repo_merged = dir.join("merged");
        let _ = fs::create_dir_all(repo_merged.join(".ratchet"));
        let _ = fs::write(
            repo_merged.join("ratchet.toml"),
            "[project]\nname = \"merged\"\nschema_version = 1\n",
        );
        let _ = fs::write(
            repo_merged.join(".ratchet/timing.jsonl"),
            "{\"key\":\"lint\",\"seconds\":1.0,\"exit\":1,\"status\":\"failed\",\"at\":\"2026-03-01T10:00:00Z\"}\n",
        );
        let _ = fs::write(
            repo_merged.join(".ratchet/telemetry.jsonl"),
            "{\"version\":1,\"ts\":1780000000,\"kind\":\"gate_run\",\"repo\":\"merged\",\"gate\":\"lint\",\"status\":\"pass\",\"duration_s\":0.8,\"caught_defect\":false}\n",
        );

        let merged_status = super::scan_local_repo(&repo_merged, &versions, "1.0.3");
        assert_eq!(merged_status.recent_failed_gates, Vec::<String>::new());
        assert!(merged_status.healthy);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn excludes_plugin_install_caches_from_discovery() {
        let dir = temp_dir("plugin-caches");
        for excluded in [
            ".grok/installed-plugins/ratchet-65a6d567",
            ".claude/plugins/cache/ratchet",
            ".gemini/config/plugins/ratchet",
            ".codex/plugins/ratchet",
            ".ratchet/versions/1.0.8",
            "installed-plugins/ratchet-abc",
            "plugins/cache/ratchet-xyz",
        ] {
            let repo = dir.join(excluded);
            let _ = fs::create_dir_all(&repo);
            let _ = fs::write(
                repo.join("ratchet.toml"),
                "[project]\nname = \"plugin-copy\"\nschema_version = 1\n",
            );
        }
        for included in ["src/real-app", "data/cache/cached-app"] {
            let repo = dir.join(included);
            let _ = fs::create_dir_all(&repo);
            let _ = fs::write(
                repo.join("ratchet.toml"),
                "[project]\nname = \"real\"\nschema_version = 1\n",
            );
        }

        let found = discover_repos(std::slice::from_ref(&dir));
        assert_eq!(
            found,
            vec![dir.join("data/cache/cached-app"), dir.join("src/real-app")]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ages_out_stale_failed_and_slow_gates_beyond_24h_window() {
        let dir = temp_dir("stale-window");
        let versions = dir.join("versions");
        let repo = dir.join("aged");
        let _ = fs::create_dir_all(repo.join(".ratchet"));
        let _ = fs::write(
            repo.join("ratchet.toml"),
            "[project]\nname = \"aged\"\nschema_version = 1\n",
        );
        let _ = fs::write(
            repo.join(".ratchet/timing.jsonl"),
            concat!(
                "{\"key\":\"old-fail\",\"seconds\":45.0,\"exit\":1,\"status\":\"fail\",\"ts\":1700000000}\n",
                "{\"key\":\"boundary-fail\",\"seconds\":35.0,\"exit\":1,\"status\":\"fail\",\"ts\":1700003600}\n",
                "{\"key\":\"zero-ts-fail\",\"seconds\":1.0,\"exit\":1,\"status\":\"fail\"}\n",
                "{\"key\":\"latest-ok\",\"seconds\":1.0,\"exit\":0,\"status\":\"pass\",\"ts\":1700090000}\n",
            ),
        );

        let status = super::scan_local_repo(&repo, &versions, "1.0.12");
        assert_eq!(
            status.recent_failed_gates,
            vec![String::from("boundary-fail"), String::from("zero-ts-fail")]
        );
        assert_eq!(
            status.recent_slow_gates,
            vec![String::from("boundary-fail")]
        );
        assert!(!status.healthy);

        let repo_clean = dir.join("aged-clean");
        let _ = fs::create_dir_all(repo_clean.join(".ratchet"));
        let _ = fs::write(
            repo_clean.join("ratchet.toml"),
            "[project]\nname = \"aged-clean\"\nschema_version = 1\n",
        );
        let _ = fs::write(
            repo_clean.join(".ratchet/timing.jsonl"),
            concat!(
                "{\"key\":\"old-fail\",\"seconds\":45.0,\"exit\":1,\"status\":\"fail\",\"ts\":1700000000}\n",
                "{\"key\":\"latest-ok\",\"seconds\":1.0,\"exit\":0,\"status\":\"pass\",\"ts\":1700090000}\n",
            ),
        );
        let clean = super::scan_local_repo(&repo_clean, &versions, "1.0.12");
        assert_eq!(clean.recent_failed_gates, Vec::<String>::new());
        assert_eq!(clean.recent_slow_gates, Vec::<String>::new());
        assert!(clean.healthy);

        let _ = fs::remove_dir_all(&dir);
    }
}
