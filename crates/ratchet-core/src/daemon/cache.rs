use crate::crypto::{encode_hex, sha256};
use crate::json::{JsonValue, parse_json};
use crate::workspace::{FileFingerprintCache, effective_command_hash};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use super::{CACHE_LOCK_SEQ, CACHE_SAVE_SEQ, MAX_HISTORY_ENTRIES};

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

pub(super) fn daemon_command_cache_key_with(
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

pub(super) fn daemon_command_cache_key(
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
    pub(super) history: BTreeMap<String, CachedGateEntry>,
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

pub(super) struct CacheDiskLock {
    lock_path: PathBuf,
    owner: String,
}

pub(super) fn is_stale_cache_lock(lock_path: &Path) -> bool {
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
    pub(super) fn acquire(cache_path: &Path) -> Option<Self> {
        Self::acquire_with_attempts(cache_path, 40)
    }

    pub(super) fn acquire_with_attempts(cache_path: &Path, max_attempts: usize) -> Option<Self> {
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
