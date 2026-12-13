use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ratchet_core::crypto::sha256_hex;
use ratchet_core::pipeline::parity::format_utc_iso;
use ratchet_core::{JsonValue, parse_json};

pub const LOG_NAME: &str = "ratchet-guard-events.jsonl";
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const LIMIT: usize = 4096;
const CLIP: usize = 64;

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

fn prev_from_bytes(existing: &[u8]) -> String {
    for raw in existing.split(|&b| b == b'\n').rev() {
        let trimmed = raw
            .iter()
            .position(|&b| !b.is_ascii_whitespace())
            .map(|_| raw);
        let Some(line) = trimmed else {
            continue;
        };
        if let Ok(text) = std::str::from_utf8(line)
            && let Ok(parsed) = parse_json(text)
            && let Some(digest) = parsed.get("digest").and_then(JsonValue::as_str)
            && is_hex64(digest)
        {
            return String::from(digest);
        }
        return sha256_hex(line);
    }
    String::from(GENESIS)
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
    let existing = match fs::symlink_metadata(log) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return false;
            }
            fs::read(log).unwrap_or_default()
        }
        Err(_) => Vec::new(),
    };
    let prev = if existing.is_empty() {
        String::from(GENESIS)
    } else {
        prev_from_bytes(&existing)
    };
    let needs_nl = !existing.is_empty() && !existing.ends_with(b"\n");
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
    use std::sync::atomic::{AtomicU64, Ordering};

    use ratchet_core::{JsonValue, parse_json};

    use super::{GENESIS, LOG_NAME, append_event, digest_of};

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
}
