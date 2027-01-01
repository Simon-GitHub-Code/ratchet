use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::crypto::sha256_hex;
use crate::json::{JsonValue, parse_json};
use crate::workspace::{push_framed, resolve_git_common_dir};

pub const DEFAULT_CACHE_MAX_GB: u64 = 10;
pub const VERDICT_KEY_DOMAIN: &str = "ratchet.verdict.key.v1";
pub const VERDICT_SCHEMA_VERSION: u64 = 1;
const PRUNE_TARGET_PCT: u64 = 85;
const GIB: u64 = 1024 * 1024 * 1024;
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

#[must_use]
pub fn cache_root_from_env(
    ratchet_cache_dir: Option<&str>,
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
    temp_dir: &Path,
) -> PathBuf {
    if let Some(dir) = ratchet_cache_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = xdg_cache_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("ratchet");
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join(".cache").join("ratchet");
    }
    temp_dir.join("ratchet-cache")
}

#[must_use]
pub fn default_cache_root() -> PathBuf {
    cache_root_from_env(
        std::env::var("RATCHET_CACHE_DIR").ok().as_deref(),
        std::env::var("XDG_CACHE_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
        &std::env::temp_dir(),
    )
}

#[must_use]
pub fn workspace_cache_key(root: &Path) -> String {
    let anchor = resolve_git_common_dir(root).unwrap_or_else(|| root.to_path_buf());
    let canonical = fs::canonicalize(&anchor).unwrap_or(anchor);
    let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
    digest[..16].to_owned()
}

#[must_use]
pub fn workspace_subdir_in(cache_root: &Path, root: &Path, subdir: &str) -> PathBuf {
    cache_root
        .join("workspaces")
        .join(workspace_cache_key(root))
        .join(subdir)
}

#[must_use]
pub fn workspace_subdir(root: &Path, subdir: &str) -> PathBuf {
    workspace_subdir_in(&default_cache_root(), root, subdir)
}

#[must_use]
pub fn parse_cache_max_bytes(raw: Option<&str>) -> Option<u64> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(DEFAULT_CACHE_MAX_GB.saturating_mul(GIB));
    };
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "none") {
        return None;
    }
    trimmed
        .parse::<u64>()
        .ok()
        .map_or(Some(DEFAULT_CACHE_MAX_GB.saturating_mul(GIB)), |gb| {
            Some(gb.saturating_mul(GIB))
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolDigest {
    Missing,
    Hash(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictKeyInput<'a> {
    pub gate_id: &'a str,
    pub command: &'a [String],
    pub tool_digests: &'a [(String, ToolDigest)],
    pub env_vars: &'a [(String, Option<String>)],
    pub input_cone: &'a [(String, String)],
}

#[must_use]
pub fn compute_verdict_key(input: &VerdictKeyInput<'_>) -> String {
    let mut buf = Vec::new();
    push_framed(&mut buf, "domain", VERDICT_KEY_DOMAIN.as_bytes());
    push_framed(&mut buf, "gate_id", input.gate_id.as_bytes());
    push_framed(
        &mut buf,
        "cmd_count",
        input.command.len().to_string().as_bytes(),
    );
    for arg in input.command {
        push_framed(&mut buf, "cmd_arg", arg.as_bytes());
    }

    let mut tools: Vec<(&str, &ToolDigest)> = input
        .tool_digests
        .iter()
        .map(|(name, digest)| (name.as_str(), digest))
        .collect();
    tools.sort_by(|a, b| a.0.cmp(b.0));
    push_framed(&mut buf, "tool_count", tools.len().to_string().as_bytes());
    for (name, digest) in tools {
        push_framed(&mut buf, "tool_name", name.as_bytes());
        match digest {
            ToolDigest::Missing => push_framed(&mut buf, "tool_digest", b"M"),
            ToolDigest::Hash(h) => {
                let mut tagged = Vec::with_capacity(2 + h.len());
                tagged.extend_from_slice(b"H:");
                tagged.extend_from_slice(h.as_bytes());
                push_framed(&mut buf, "tool_digest", &tagged);
            }
        }
    }

    let mut envs: Vec<(&str, Option<&str>)> = input
        .env_vars
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_deref()))
        .collect();
    envs.sort_by(|a, b| a.0.cmp(b.0));
    push_framed(&mut buf, "env_count", envs.len().to_string().as_bytes());
    for (name, val) in envs {
        push_framed(&mut buf, "env_name", name.as_bytes());
        match val {
            Some(v) => {
                let mut tagged = Vec::with_capacity(2 + v.len());
                tagged.extend_from_slice(b"S:");
                tagged.extend_from_slice(v.as_bytes());
                push_framed(&mut buf, "env_val", &tagged);
            }
            None => push_framed(&mut buf, "env_val", b"U"),
        }
    }

    let mut cone: Vec<(&str, &str)> = input
        .input_cone
        .iter()
        .map(|(rel, digest)| (rel.as_str(), digest.as_str()))
        .collect();
    cone.sort_unstable();
    push_framed(&mut buf, "input_count", cone.len().to_string().as_bytes());
    for (rel, digest) in cone {
        push_framed(&mut buf, "input_path", rel.as_bytes());
        push_framed(&mut buf, "input_digest", digest.as_bytes());
    }
    sha256_hex(&buf)
}

#[must_use]
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictRecord {
    pub schema_version: u64,
    pub key: String,
    pub gate_id: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub recorded_at_secs: u64,
}

impl VerdictRecord {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("schema_version"),
                JsonValue::U64(self.schema_version),
            ),
            (String::from("key"), JsonValue::Str(self.key.clone())),
            (
                String::from("gate_id"),
                JsonValue::Str(self.gate_id.clone()),
            ),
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
            (String::from("stdout"), JsonValue::Str(self.stdout.clone())),
            (String::from("stderr"), JsonValue::Str(self.stderr.clone())),
            (
                String::from("recorded_at_secs"),
                JsonValue::U64(self.recorded_at_secs),
            ),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Option<Self> {
        Some(Self {
            schema_version: val.get("schema_version")?.as_u64()?,
            key: val.get("key")?.as_str()?.to_owned(),
            gate_id: val.get("gate_id")?.as_str()?.to_owned(),
            command: val.get("command")?.as_str()?.to_owned(),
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
            recorded_at_secs: val
                .get("recorded_at_secs")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
        })
    }
}

#[derive(Debug, Clone)]
pub struct VerdictStore {
    root: PathBuf,
    max_bytes: Option<u64>,
}

impl VerdictStore {
    #[must_use]
    pub fn new(cache_root: PathBuf) -> Self {
        let max_bytes =
            parse_cache_max_bytes(std::env::var("RATCHET_CACHE_MAX_GB").ok().as_deref());
        Self {
            root: cache_root,
            max_bytes,
        }
    }

    #[must_use]
    pub const fn with_max_bytes(cache_root: PathBuf, max_bytes: Option<u64>) -> Self {
        Self {
            root: cache_root,
            max_bytes,
        }
    }

    #[must_use]
    pub fn default_store() -> Self {
        Self::new(default_cache_root())
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn verdicts_dir(&self) -> PathBuf {
        self.root.join("v1").join("verdicts")
    }

    #[must_use]
    pub fn verdict_path(&self, key: &str) -> PathBuf {
        let prefix = if key.len() >= 2 && key.is_ascii() {
            &key[..2]
        } else {
            "00"
        };
        self.verdicts_dir().join(prefix).join(format!("{key}.json"))
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<VerdictRecord> {
        let path = self.verdict_path(key);
        let text = fs::read_to_string(path).ok()?;
        let val = parse_json(&text).ok()?;
        let record = VerdictRecord::from_json_value(&val)?;
        if record.schema_version != VERDICT_SCHEMA_VERSION || record.key != key || !record.passed {
            return None;
        }
        Some(record)
    }

    pub fn record_pass(&self, record: &VerdictRecord) -> bool {
        if !record.passed || record.exit_code != 0 {
            let _ = self.revoke(&record.key);
            return false;
        }
        let path = self.verdict_path(&record.key);
        if let Some(parent) = path.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return false;
        }
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
        let payload = record.to_json_value().to_json();
        let wrote = fs::write(&tmp, payload).and_then(|()| fs::rename(&tmp, &path));
        if wrote.is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        if let Some(max_bytes) = self.max_bytes {
            let _ = prune_cache(&self.verdicts_dir(), max_bytes, false);
        }
        true
    }

    #[must_use]
    pub fn revoke(&self, key: &str) -> bool {
        let path = self.verdict_path(key);
        fs::remove_file(path).is_ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowVerdictOutcome {
    pub contradiction: bool,
    pub report: Option<String>,
}

#[must_use]
pub fn check_shadow_contradiction(
    store: &VerdictStore,
    cached: &VerdictRecord,
    live_exit_code: i32,
) -> ShadowVerdictOutcome {
    let live_passed = live_exit_code == 0;
    if cached.passed == live_passed {
        return ShadowVerdictOutcome {
            contradiction: false,
            report: None,
        };
    }
    let _ = store.revoke(&cached.key);
    let cached_label = if cached.passed { "pass" } else { "fail" };
    let live_label = if live_passed { "pass" } else { "fail" };
    ShadowVerdictOutcome {
        contradiction: true,
        report: Some(format!(
            "CONTRADICTION: gate={} key={} cached={cached_label} live={live_label} (exit={live_exit_code})",
            cached.gate_id, cached.key
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneReport {
    pub cache_root: PathBuf,
    pub max_bytes: u64,
    pub target_bytes: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub bytes_reclaimed: u64,
    pub files_removed: usize,
    pub dry_run: bool,
}

impl PruneReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("cache_root"),
                JsonValue::Str(self.cache_root.display().to_string()),
            ),
            (String::from("max_bytes"), JsonValue::U64(self.max_bytes)),
            (
                String::from("target_bytes"),
                JsonValue::U64(self.target_bytes),
            ),
            (
                String::from("bytes_before"),
                JsonValue::U64(self.bytes_before),
            ),
            (
                String::from("bytes_after"),
                JsonValue::U64(self.bytes_after),
            ),
            (
                String::from("bytes_reclaimed"),
                JsonValue::U64(self.bytes_reclaimed),
            ),
            (
                String::from("files_removed"),
                JsonValue::U64(u64::try_from(self.files_removed).unwrap_or(u64::MAX)),
            ),
            (String::from("dry_run"), JsonValue::Bool(self.dry_run)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mode = if self.dry_run { " (dry-run)" } else { "" };
        let mut out = String::new();
        let _ = writeln!(
            out,
            "ratchet cache prune{mode}: {} -> {} bytes (reclaimed {} bytes, removed {} files, limit {} bytes, target {} bytes)",
            self.bytes_before,
            self.bytes_after,
            self.bytes_reclaimed,
            self.files_removed,
            self.max_bytes,
            self.target_bytes,
        );
        out
    }
}

fn collect_cache_files(dir: &Path, out: &mut Vec<(u128, PathBuf, u64)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for (path, meta) in entries.flatten().filter_map(|entry| {
        let path = entry.path();
        fs::symlink_metadata(&path).ok().map(|meta| (path, meta))
    }) {
        if meta.file_type().is_dir() {
            collect_cache_files(&path, out);
        } else if meta.file_type().is_file() {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.push((mtime_ns, path, meta.len()));
        }
    }
}

#[must_use]
pub fn prune_cache(cache_root: &Path, max_bytes: u64, dry_run: bool) -> PruneReport {
    let target_bytes = if max_bytes == 0 {
        0
    } else {
        max_bytes.saturating_mul(PRUNE_TARGET_PCT) / 100
    };
    let mut files = Vec::new();
    collect_cache_files(cache_root, &mut files);
    let bytes_before = files
        .iter()
        .fold(0u64, |acc, (_, _, sz)| acc.saturating_add(*sz));
    if bytes_before <= max_bytes {
        return PruneReport {
            cache_root: cache_root.to_path_buf(),
            max_bytes,
            target_bytes,
            bytes_before,
            bytes_after: bytes_before,
            bytes_reclaimed: 0,
            files_removed: 0,
            dry_run,
        };
    }
    files.sort();
    let mut remaining = bytes_before;
    let mut reclaimed = 0u64;
    let mut removed = 0usize;
    for (_, path, size) in files {
        if remaining <= target_bytes {
            break;
        }
        let removed_now = dry_run || fs::remove_file(&path).is_ok();
        let delta = u64::from(removed_now).saturating_mul(size);
        remaining = remaining.saturating_sub(delta);
        reclaimed = reclaimed.saturating_add(delta);
        removed += usize::from(removed_now);
    }
    PruneReport {
        cache_root: cache_root.to_path_buf(),
        max_bytes,
        target_bytes,
        bytes_before,
        bytes_after: remaining,
        bytes_reclaimed: reclaimed,
        files_removed: removed,
        dry_run,
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::*;

    static VC_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = VC_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-vc-{label}-{}-{seq}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn cache_root_and_max_bytes_and_workspace_helpers() {
        let tmp = Path::new("/tmp/fallback");
        assert_eq!(
            cache_root_from_env(Some(" /custom "), Some("/xdg"), Some("/home"), tmp),
            PathBuf::from("/custom")
        );
        assert_eq!(
            cache_root_from_env(Some("  "), Some("/xdg"), Some("/home"), tmp),
            PathBuf::from("/xdg/ratchet")
        );
        assert_eq!(
            cache_root_from_env(None, None, Some("/home/u"), tmp),
            PathBuf::from("/home/u/.cache/ratchet")
        );
        assert_eq!(
            cache_root_from_env(None, None, None, tmp),
            PathBuf::from("/tmp/fallback/ratchet-cache")
        );
        assert!(!default_cache_root().as_os_str().is_empty());

        let default_bytes = DEFAULT_CACHE_MAX_GB * GIB;
        assert_eq!(parse_cache_max_bytes(None), Some(default_bytes));
        assert_eq!(parse_cache_max_bytes(Some("")), Some(default_bytes));
        assert_eq!(parse_cache_max_bytes(Some("0")), None);
        assert_eq!(parse_cache_max_bytes(Some("off")), None);
        assert_eq!(parse_cache_max_bytes(Some("NONE")), None);
        assert_eq!(parse_cache_max_bytes(Some("4")), Some(4 * GIB));
        assert_eq!(parse_cache_max_bytes(Some("bogus")), Some(default_bytes));

        let repo = temp_dir("ws");
        let k = workspace_cache_key(&repo);
        assert_eq!(k.len(), 16);
        let sub = workspace_subdir_in(tmp, &repo, "rustdoc-target");
        assert!(sub.ends_with("rustdoc-target"));
        assert!(sub.to_string_lossy().contains(&k));
        let _ = workspace_subdir(&repo, "bite-slots");
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn verdict_key_is_framed_tagged_and_order_independent() {
        let cmd = vec![String::from("cargo"), String::from("test")];
        let tools_a = vec![
            (String::from("rustc"), ToolDigest::Hash(String::from("aaa"))),
            (String::from("clippy"), ToolDigest::Missing),
        ];
        let tools_b = vec![
            (String::from("clippy"), ToolDigest::Missing),
            (String::from("rustc"), ToolDigest::Hash(String::from("aaa"))),
        ];
        let envs_a = vec![
            (String::from("B"), Some(String::from("2"))),
            (String::from("A"), None),
        ];
        let envs_b = vec![
            (String::from("A"), None),
            (String::from("B"), Some(String::from("2"))),
        ];
        let cone_a = vec![
            (String::from("src/b.rs"), String::from("d2")),
            (String::from("src/a.rs"), String::from("d1")),
        ];
        let cone_b = vec![
            (String::from("src/a.rs"), String::from("d1")),
            (String::from("src/b.rs"), String::from("d2")),
        ];

        let k1 = compute_verdict_key(&VerdictKeyInput {
            gate_id: "test",
            command: &cmd,
            tool_digests: &tools_a,
            env_vars: &envs_a,
            input_cone: &cone_a,
        });
        let k2 = compute_verdict_key(&VerdictKeyInput {
            gate_id: "test",
            command: &cmd,
            tool_digests: &tools_b,
            env_vars: &envs_b,
            input_cone: &cone_b,
        });
        assert_eq!(k1.len(), 64);
        assert_eq!(k1, k2);

        let envs_set_empty = vec![
            (String::from("A"), Some(String::new())),
            (String::from("B"), Some(String::from("2"))),
        ];
        let k3 = compute_verdict_key(&VerdictKeyInput {
            gate_id: "test",
            command: &cmd,
            tool_digests: &tools_a,
            env_vars: &envs_set_empty,
            input_cone: &cone_a,
        });
        assert_ne!(k1, k3);
    }

    #[test]
    fn verdict_store_records_passes_revokes_failures_and_checks_shadow() {
        let root = temp_dir("store");
        let store = VerdictStore::with_max_bytes(root.clone(), Some(1024 * 1024));
        assert_eq!(store.root(), root.as_path());
        let def = VerdictStore::default_store();
        assert!(!def.root().as_os_str().is_empty());
        assert!(store.verdict_path("a").ends_with("00/a.json"));

        let key = sha256_hex(b"sample-key");
        let pass = VerdictRecord {
            schema_version: VERDICT_SCHEMA_VERSION,
            key: key.clone(),
            gate_id: String::from("lint"),
            command: String::from("echo ok"),
            passed: true,
            exit_code: 0,
            duration_ms: 12,
            stdout: String::from("ok\n"),
            stderr: String::new(),
            recorded_at_secs: now_epoch_secs(),
        };
        assert!(store.get(&key).is_none());
        assert!(store.record_pass(&pass));
        assert_eq!(store.get(&key), Some(pass.clone()));

        let agree = check_shadow_contradiction(&store, &pass, 0);
        assert!(!agree.contradiction);
        assert!(agree.report.is_none());

        let contradict = check_shadow_contradiction(&store, &pass, 1);
        assert!(contradict.contradiction);
        assert!(
            contradict.report.as_deref().is_some_and(
                |r| r.contains("CONTRADICTION:") && r.contains("cached=pass live=fail")
            )
        );
        assert!(store.get(&key).is_none());

        let fail_rec = VerdictRecord {
            passed: false,
            exit_code: 1,
            ..pass.clone()
        };
        assert!(store.record_pass(&pass));
        assert!(!store.record_pass(&fail_rec));
        assert!(store.get(&key).is_none());

        let fail_contradict = check_shadow_contradiction(&store, &fail_rec, 0);
        assert!(
            fail_contradict
                .report
                .as_deref()
                .is_some_and(|r| r.contains("cached=fail live=pass"))
        );

        let bad_ver = VerdictRecord {
            schema_version: 99,
            ..pass.clone()
        };
        let path = store.verdict_path(&key);
        let _ = fs::write(&path, bad_ver.to_json_value().to_json());
        assert!(store.get(&key).is_none());
        assert!(store.revoke(&key));
        assert!(!store.revoke(&key));

        let unwritable = root.join("file-blocker");
        let _ = fs::write(&unwritable, b"x");
        let bad_store = VerdictStore::with_max_bytes(unwritable, None);
        assert!(!bad_store.record_pass(&pass));

        let blocked_dir = root.join("blocked-dir");
        let _ = fs::create_dir_all(blocked_dir.join("v1/verdicts/ab"));
        let _ = fs::write(blocked_dir.join("v1/verdicts/ab/ab12.json"), b"x");
        let rename_store = VerdictStore::with_max_bytes(blocked_dir, None);
        let dir_key = String::from("ab12");
        let _ = fs::remove_file(rename_store.verdict_path(&dir_key));
        let _ = fs::create_dir_all(rename_store.verdict_path(&dir_key));
        let dir_rec = VerdictRecord {
            key: dir_key,
            ..pass
        };
        assert!(!rename_store.record_pass(&dir_rec));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_cache_reclaims_oldest_files_and_supports_dry_run_and_zero_max() {
        let root = temp_dir("prune");
        let missing = root.join("does-not-exist");
        let empty = prune_cache(&missing, 100, false);
        assert_eq!(empty.bytes_before, 0);
        assert_eq!(empty.files_removed, 0);
        assert!(empty.to_json().contains("\"bytes_reclaimed\":0"));
        assert!(empty.format_text().contains("ratchet cache prune:"));

        let cache = root.join("cache");
        let _ = fs::create_dir_all(cache.join("sub"));
        let f1 = cache.join("a.bin");
        let f2 = cache.join("sub/b.bin");
        let f3 = cache.join("c.bin.tmp.1");
        let _ = fs::write(&f1, vec![b'1'; 40]);
        thread::sleep(Duration::from_millis(15));
        let _ = fs::write(&f2, vec![b'2'; 40]);
        thread::sleep(Duration::from_millis(15));
        let _ = fs::write(&f3, vec![b'3'; 40]);
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&f1, cache.join("link.bin"));
        }

        let under = prune_cache(&cache, 200, false);
        assert_eq!(under.files_removed, 0);
        assert_eq!(under.bytes_after, 120);

        let dry = prune_cache(&cache, 100, true);
        assert!(dry.dry_run);
        assert_eq!(dry.target_bytes, 85);
        assert_eq!(dry.files_removed, 1);
        assert_eq!(dry.bytes_after, 80);
        assert!(dry.format_text().contains("(dry-run)"));
        assert!(f1.exists());

        let wet = prune_cache(&cache, 100, false);
        assert_eq!(wet.files_removed, 1);
        assert!(!f1.exists());
        assert!(f2.exists());
        assert!(f3.exists());

        let zero = prune_cache(&cache, 0, false);
        assert_eq!(zero.target_bytes, 0);
        assert_eq!(zero.bytes_after, 0);
        assert_eq!(zero.files_removed, 2);

        let _ = fs::remove_dir_all(&root);
    }
}
