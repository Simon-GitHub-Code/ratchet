use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ratchet_core::crypto::sha256_hex;
use ratchet_core::pipeline::parity::format_utc_iso;
use ratchet_core::{JsonValue, parse_json};

pub const LOG_NAME: &str = "ratchet-guard-events.jsonl";
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const LIMIT: usize = 4096;
const TAIL_BYTES: u64 = 8192;
const CLIP: usize = 64;
const LOCK_ATTEMPTS: usize = 250;
const LOCK_BACKOFF_MS: u64 = 2;
const STALE_EMPTY_SECS: u64 = 2;

pub(crate) struct FileLock {
    lock_path: PathBuf,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

pub(crate) fn lock_path_for(target: &Path) -> PathBuf {
    let mut raw = target.as_os_str().to_os_string();
    raw.push(".lock");
    PathBuf::from(raw)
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

fn lock_is_stale(lock_path: &Path, now: SystemTime) -> bool {
    if let Ok(raw) = fs::read_to_string(lock_path)
        && let Some(pid) = raw
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u32>().ok())
    {
        return !is_pid_alive(pid);
    }
    fs::metadata(lock_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_some_and(|age| age >= Duration::from_secs(STALE_EMPTY_SECS))
}

impl FileLock {
    pub(crate) fn acquire(target: &Path) -> Option<Self> {
        Self::acquire_with(target, LOCK_ATTEMPTS, SystemTime::now())
    }

    fn acquire_with(target: &Path, attempts: usize, now: SystemTime) -> Option<Self> {
        let lock_path = lock_path_for(target);
        for _ in 0..attempts {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let pid_line = format!("{}\n", std::process::id());
                    let _ = file.write_all(pid_line.as_bytes());
                    return Some(Self { lock_path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if lock_is_stale(&lock_path, now) {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                    thread::sleep(Duration::from_millis(LOCK_BACKOFF_MS));
                }
                Err(_) => return None,
            }
        }
        None
    }
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[must_use]
pub fn digest_of(prev: &str, fields: &[(String, JsonValue)]) -> String {
    let mut sorted = fields.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical = JsonValue::Object(vec![
        (String::from("fields"), JsonValue::Object(sorted)),
        (String::from("prev"), JsonValue::Str(String::from(prev))),
    ])
    .to_json();
    sha256_hex(canonical.as_bytes())
}

fn clip_str(s: &str) -> String {
    s.chars().take(CLIP).collect()
}

fn build_line(
    at: &str,
    decision: &str,
    tool: Option<&str>,
    rule: &str,
    detail: &str,
    branch: Option<&str>,
    prev: &str,
) -> String {
    let fields = vec![
        (String::from("at"), JsonValue::Str(String::from(at))),
        (
            String::from("branch"),
            branch.map_or(JsonValue::Null, |b| JsonValue::Str(String::from(b))),
        ),
        (
            String::from("decision"),
            JsonValue::Str(String::from(decision)),
        ),
        (String::from("detail"), JsonValue::Str(String::from(detail))),
        (String::from("rule"), JsonValue::Str(String::from(rule))),
        (
            String::from("tool"),
            tool.map_or(JsonValue::Null, |t| JsonValue::Str(String::from(t))),
        ),
    ];
    let digest = digest_of(prev, &fields);
    let mut full = fields.clone();
    full.push((String::from("prev"), JsonValue::Str(String::from(prev))));
    full.push((String::from("digest"), JsonValue::Str(digest)));
    let text = JsonValue::Object(full).to_json();
    if text.len() + 1 < LIMIT {
        return format!("{text}\n");
    }
    let mut truncated: Vec<(String, JsonValue)> = fields
        .into_iter()
        .map(|(k, v)| match v {
            JsonValue::Str(s) => (k, JsonValue::Str(clip_str(&s))),
            other => (k, other),
        })
        .collect();
    truncated.push((String::from("truncated"), JsonValue::Bool(true)));
    let trunc_digest = digest_of(prev, &truncated);
    truncated.push((String::from("prev"), JsonValue::Str(String::from(prev))));
    truncated.push((String::from("digest"), JsonValue::Str(trunc_digest)));
    format!("{}\n", JsonValue::Object(truncated).to_json())
}

fn digest_from_line(line: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(line)
        && let Ok(parsed) = parse_json(text)
        && let Some(digest) = parsed.get("digest").and_then(JsonValue::as_str)
        && is_hex64(digest)
    {
        return String::from(digest);
    }
    sha256_hex(line)
}

fn prev_from_bytes(existing: &[u8]) -> String {
    for raw in existing.split(|&b| b == b'\n').rev() {
        if raw.iter().any(|&b| !b.is_ascii_whitespace()) {
            return digest_from_line(raw);
        }
    }
    String::from(GENESIS)
}

fn read_prev_and_newline(log: &Path, len: u64) -> Option<(String, bool)> {
    if len == 0 {
        return Some((String::from(GENESIS), false));
    }
    let mut file = File::open(log).ok()?;
    let offset = len.saturating_sub(TAIL_BYTES);
    let _ = file.seek(SeekFrom::Start(offset)).ok()?;
    let mut tail = Vec::new();
    let _ = file.read_to_end(&mut tail).ok()?;
    let needs_nl = !tail.is_empty() && !tail.ends_with(b"\n");
    if offset == 0 {
        return Some((prev_from_bytes(&tail), needs_nl));
    }
    if let Some(first_nl) = tail.iter().position(|&b| b == b'\n') {
        let complete = &tail[first_nl + 1..];
        if complete.iter().any(|&b| !b.is_ascii_whitespace()) {
            return Some((prev_from_bytes(complete), needs_nl));
        }
    }
    let full = fs::read(log).ok()?;
    Some((prev_from_bytes(&full), needs_nl))
}

fn now_utc_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_utc_iso(secs)
}

#[must_use]
pub fn append_event(
    log: &Path,
    decision: &str,
    tool: Option<&str>,
    rule: &str,
    detail: &str,
    branch: Option<&str>,
) -> bool {
    let Some(_lock) = FileLock::acquire(log) else {
        return false;
    };
    let len = match fs::symlink_metadata(log) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return false;
            }
            meta.len()
        }
        Err(_) => 0,
    };
    let Some((prev, needs_nl)) = read_prev_and_newline(log, len) else {
        return false;
    };
    let line = build_line(&now_utc_iso(), decision, tool, rule, detail, branch, &prev);
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) else {
        return false;
    };
    let payload = if needs_nl { format!("\n{line}") } else { line };
    file.write_all(payload.as_bytes()).is_ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, SystemTime};

    use ratchet_core::{JsonValue, parse_json};

    use super::{FileLock, GENESIS, LOG_NAME, append_event, digest_of, lock_path_for};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-guards-events-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn appends_chained_events_truncates_oversized_and_rejects_symlinks() {
        let base = temp_dir("chain");
        let log = base.join(LOG_NAME);
        assert!(append_event(
            &log,
            "deny",
            Some("Bash"),
            "push-main",
            "git push origin main",
            Some("main"),
        ));
        assert!(append_event(
            &log,
            "ask",
            None,
            "unreadable",
            &"x".repeat(5000),
            None,
        ));
        let content = fs::read_to_string(&log).unwrap_or_default();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let first = parse_json(lines[0]).unwrap_or(JsonValue::Null);
        let second = parse_json(lines[1]).unwrap_or(JsonValue::Null);
        assert_eq!(first.get("prev").and_then(JsonValue::as_str), Some(GENESIS));
        let first_digest = first
            .get("digest")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        assert_eq!(
            second.get("prev").and_then(JsonValue::as_str),
            Some(first_digest)
        );
        assert_eq!(
            second.get("truncated").and_then(JsonValue::as_bool),
            Some(true)
        );

        let raw_log = base.join("raw.jsonl");
        let _ = fs::write(&raw_log, "not-json");
        assert!(append_event(&raw_log, "deny", Some("Bash"), "r", "d", None));
        let raw_lines: Vec<String> = fs::read_to_string(&raw_log)
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(raw_lines.len(), 2);

        let blank_log = base.join("blank.jsonl");
        let _ = fs::write(&blank_log, "   \n");
        assert!(append_event(&blank_log, "deny", None, "r", "d", None));

        let link = base.join("link.jsonl");
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&log, &link);
            assert!(!append_event(&link, "deny", None, "r", "d", None));
        }

        let missing_dir = base.join("no-such-dir").join(LOG_NAME);
        assert!(!append_event(&missing_dir, "deny", None, "r", "d", None));

        let d = digest_of(GENESIS, &[(String::from("a"), JsonValue::U64(1))]);
        assert_eq!(d.len(), 64);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tail_seek_lock_recovery_and_concurrent_writers_preserve_hash_chain() {
        let base = temp_dir("concurrent");
        let log = Arc::new(base.join(LOG_NAME));

        let stale_target = base.join("stale.jsonl");
        let stale_lock = lock_path_for(&stale_target);
        let _ = fs::write(&stale_lock, "99999999\n");
        assert!(FileLock::acquire(&stale_target).is_some());
        assert!(!stale_lock.exists());

        let _ = fs::write(&stale_lock, "");
        assert!(
            FileLock::acquire_with(
                &stale_target,
                2,
                SystemTime::now() + Duration::from_secs(10),
            )
            .is_some()
        );

        let _ = fs::write(&stale_lock, format!("{}\n", std::process::id()));
        assert!(FileLock::acquire_with(&stale_target, 2, SystemTime::now()).is_none());
        let _ = fs::remove_file(&stale_lock);

        for i in 0..40 {
            assert!(append_event(
                &log,
                "deny",
                Some("Bash"),
                "push-main",
                &format!("seed-event-{i}-{}", "p".repeat(250)),
                Some("main"),
            ));
        }
        assert!(fs::metadata(&*log).is_ok_and(|m| m.len() > super::TAIL_BYTES));

        let huge_single = base.join("huge-line.jsonl");
        let _ = fs::write(&huge_single, format!("{}\n", "z".repeat(12_000)));
        assert!(append_event(&huge_single, "deny", None, "r", "d", None));

        let trailing_ws = base.join("trailing-ws.jsonl");
        let _ = fs::write(&trailing_ws, format!("first\n{}", " ".repeat(9_000)));
        assert!(append_event(&trailing_ws, "deny", None, "r", "d", None));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm_file = base.join("perm.jsonl");
            let _ = fs::write(&perm_file, "seed\n");
            let _ = fs::set_permissions(&perm_file, fs::Permissions::from_mode(0o000));
            let _ = append_event(&perm_file, "deny", None, "r", "d", None);
            let _ = fs::set_permissions(&perm_file, fs::Permissions::from_mode(0o444));
            let _ = append_event(&perm_file, "deny", None, "r", "d", None);
            let _ = fs::set_permissions(&perm_file, fs::Permissions::from_mode(0o644));
        }

        let mut handles = Vec::new();
        for tid in 0..16 {
            let shared_log = Arc::clone(&log);
            handles.push(thread::spawn(move || {
                append_event(
                    &shared_log,
                    "deny",
                    Some("Bash"),
                    "force-push",
                    &format!("writer-{tid}"),
                    Some("feat/x"),
                )
            }));
        }
        for handle in handles {
            assert!(handle.join().is_ok_and(|ok| ok));
        }

        let content = fs::read_to_string(&*log).unwrap_or_default();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 56);
        let mut expected_prev = String::from(GENESIS);
        for line in lines {
            let parsed = parse_json(line).unwrap_or(JsonValue::Null);
            assert_eq!(
                parsed.get("prev").and_then(JsonValue::as_str),
                Some(expected_prev.as_str())
            );
            expected_prev = String::from(
                parsed
                    .get("digest")
                    .and_then(JsonValue::as_str)
                    .unwrap_or(""),
            );
            assert_eq!(expected_prev.len(), 64);
        }

        let _ = fs::remove_dir_all(&base);
    }
}
