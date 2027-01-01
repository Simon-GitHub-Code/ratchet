use crate::config::{CONFIG_FILENAME, RatchetConfig, glob_matches};
use crate::crypto::sha256_hex;
use crate::json::{JsonValue, escape_json_string, parse_json};
use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

mod budget;
mod changed;
mod jobs;
mod proven;
mod service;

#[allow(clippy::wildcard_imports)]
pub use budget::*;
#[allow(clippy::wildcard_imports)]
pub use changed::*;
#[allow(clippy::wildcard_imports)]
pub use jobs::*;
#[allow(clippy::wildcard_imports)]
pub use proven::*;
#[allow(clippy::wildcard_imports)]
pub use service::*;

pub const BINDING_PATH: &str = "docs/process/binding.md";
pub const THRESHOLDS_PATH: &str = "quality/thresholds.toml";
pub const STATE_DIR: &str = ".ratchet";
pub const TIMING_PATH: &str = ".ratchet/timing.jsonl";
pub const RUN_ENV: &str = "RATCHET_RUN";
pub const BITING_ENV: &str = "RATCHET_BITING";
pub const BASE_ENV: &str = "RATCHET_BASE";
pub const READY_ENV: &str = "RATCHET_READY";
pub const STOPPING_ENV: &str = "RATCHET_STOPPING";
pub const SENDING_ENV: &str = "RATCHET_SENDING";
pub const HOLD_WITHIN_ENV: &str = "RATCHET_HOLD_WITHIN";
pub const DEFAULT_SIGNAL_AFTER_SECS: f64 = 1.0;
pub const LOCK_WAIT_ENV: &str = "RATCHET_REPORT_WAIT_FILE";
pub const NO_RUN: &str = "none: RATCHET_RUN is not set";
pub const NO_TREE: &str = "unknown: the tree's content could not be read";
pub const CI_WORKFLOW_PATH: &str = ".github/workflows/ci.yml";

pub const DEFAULT_HEADROOM: f64 = 1.25;
pub const WORK_HEADROOM: f64 = 1.1;
pub const MIN_SET_RUNS: usize = 5;
pub const MAX_SET_RUNS: usize = 10;
pub const LOWER_SHARE: f64 = 0.8;
pub const WARN_SHARE: f64 = 75.0;
pub const PROOF_GATE: &str = "bite";
pub const FULL_PROOF_GATE: &str = "bite-all";
pub const GROUP_KIND: &str = "group";

pub const PROVEN_SCHEMA: u64 = 1;
pub const DEFAULT_MAX_AGE_SECS: f64 = 3600.0;
pub const FUTURE_SKEW_SECS: f64 = 60.0;

pub const RED_GATES_DEFAULT_LINES: usize = 40;
const RED_GATES_MAX_CHARS: usize = 6000;
const RED_GATES_CLIPPED: &str = "... (only the end of the output is shown)";

const FORGE_PAGE_LIMIT: usize = 100;
const FORGE_UNREADABLE: &str = "the forge's answer could not be read";
const FORGE_MARKER: &str = "<!-- ratchet:merge -->";
const FORGE_OWNER: &str = "merge: owner";
const FORGE_STARTS: &str =
    "the merge job starts a deep run on the default branch's tip when it next runs";
const LOOP_JOB: &str = "loop";
const WAIT_THRESHOLD: f64 = 0.1;

const SHARED_REPORTS_SECTION: &str = "## Shared reports";
const SPEED_SECTION: &str = "## Speed";
const REPORT_COLUMNS: [&str; 5] = ["Report", "Producer", "Paths", "Readers", "Judged by"];
const REPORT_MIN_REASON: usize = 10;
const REPORT_MIN_READERS: usize = 2;
pub const DEFAULT_MIN_MUTANTS_PER_SHARD: usize = 8;

const PORT_TOKEN: &str = "{port}";
const HOST_TOKEN: &str = "{host}";
const SERVICE_POLL_MS: u64 = 100;
const SERVICE_TAIL_LINES: usize = 30;
const SERVICE_HEAD_LINES: usize = 30;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[must_use]
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[must_use]
pub fn now_epoch_micros() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_micros()).ok())
        .unwrap_or(0)
}

#[must_use]
pub fn format_epoch_utc_iso(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[must_use]
pub fn now_utc_iso() -> String {
    let secs = i64::try_from(now_epoch_secs()).unwrap_or(0);
    format_epoch_utc_iso(secs)
}

const fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (year, m as u32, d as u32)
}

const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let d = day as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[must_use]
pub fn parse_iso_instant_micros(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = raw.get(0..4)?.parse().ok()?;
    let month: u32 = raw.get(5..7)?.parse().ok()?;
    let day: u32 = raw.get(8..10)?.parse().ok()?;
    let hour: u32 = raw.get(11..13)?.parse().ok()?;
    let minute: u32 = raw.get(14..16)?.parse().ok()?;
    let second: u32 = raw.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut pos = 19;
    let mut micros: i64 = 0;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while let Some(&b) = bytes.get(pos) {
            if b.is_ascii_digit() {
                pos += 1;
            } else {
                break;
            }
        }
        let frac_len = pos - frac_start;
        if frac_len == 0 || frac_len > 6 {
            return None;
        }
        let frac_str = raw.get(frac_start..pos)?;
        let mut padded = String::from(frac_str);
        while padded.len() < 6 {
            padded.push('0');
        }
        micros = padded.parse().ok()?;
    }
    let tz = raw.get(pos..)?;
    let tz_offset_secs: i64 = if tz == "Z" {
        0
    } else if tz.len() == 6 {
        let sign = match tz.as_bytes()[0] {
            b'+' => 1_i64,
            b'-' => -1_i64,
            _ => return None,
        };
        if tz.as_bytes()[3] != b':' {
            return None;
        }
        let tz_h: i64 = tz.get(1..3)?.parse().ok()?;
        let tz_m: i64 = tz.get(4..6)?.parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(tz_offset_secs)?;
    secs.checked_mul(1_000_000)?.checked_add(micros)
}

#[must_use]
pub fn format_compact_f64(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        #[allow(clippy::cast_possible_truncation)]
        let int_val = value as i64;
        return int_val.to_string();
    }
    let formatted = format!("{value:.6}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        String::from("0")
    } else {
        trimmed.to_owned()
    }
}

#[must_use]
fn json_f64(value: f64) -> JsonValue {
    let rounded = (value * 1000.0).round() / 1000.0;
    JsonValue::Float(format_compact_f64(rounded))
}

#[must_use]
pub fn json_at<'a>(mut value: &'a JsonValue, keys: &[&str]) -> Option<&'a JsonValue> {
    for key in keys {
        value = value.get(key)?;
    }
    Some(value)
}

#[must_use]
pub fn parse_json_stream(text: &str) -> Option<Vec<JsonValue>> {
    let bytes = text.as_bytes();
    let mut pos = 0;
    let mut docs = Vec::new();
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let end = scan_json_document_end(text, pos)?;
        let slice = &text[pos..end];
        let parsed = parse_json(slice).ok()?;
        docs.push(parsed);
        pos = end;
    }
    if docs.is_empty() { None } else { Some(docs) }
}

fn scan_json_document_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let first = *bytes.get(start)?;
    match first {
        b'{' | b'[' => {
            let mut depth: usize = 0;
            let mut in_str = false;
            let mut escaped = false;
            let mut i = start;
            while i < bytes.len() {
                let b = bytes[i];
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            if depth == 0 {
                                return Some(i + 1);
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            None
        }
        b'"' => {
            let mut escaped = false;
            let mut i = start + 1;
            while i < bytes.len() {
                let b = bytes[i];
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    return Some(i + 1);
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'{' | b'[' | b'"')
            {
                i += 1;
            }
            Some(i)
        }
    }
}

fn format_json_pretty_inner(val: &JsonValue, indent: usize, out: &mut String) {
    match val {
        JsonValue::Null
        | JsonValue::Bool(_)
        | JsonValue::U64(_)
        | JsonValue::I64(_)
        | JsonValue::Float(_)
        | JsonValue::Str(_) => out.push_str(&val.to_json()),
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..(indent + 2) {
                    out.push(' ');
                }
                format_json_pretty_inner(item, indent + 2, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        JsonValue::Object(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..(indent + 2) {
                    out.push(' ');
                }
                out.push_str(&escape_json_string(k));
                out.push_str(": ");
                format_json_pretty_inner(v, indent + 2, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
    }
}

#[must_use]
pub fn to_json_pretty(val: &JsonValue) -> String {
    let mut out = String::new();
    format_json_pretty_inner(val, 0, &mut out);
    out
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create dir: {e}"))?;
    }
    Ok(())
}

/// # Errors
/// Returns an error if the parent directory cannot be created, or writing/renaming fails.
pub fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    ensure_parent_dir(path)?;
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ratchet");
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"));
    let write_res = fs::write(&tmp, content.as_bytes());
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {err}", tmp.display()));
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to rename to {}: {err}", path.display()));
    }
    Ok(())
}

/// # Errors
/// Returns an error if the report file cannot be opened or written.
pub fn append_jsonl(path: &Path, record: &JsonValue) -> Result<(), String> {
    ensure_parent_dir(path)?;
    let needs_leading_newline = fs::File::open(path)
        .and_then(|mut f| {
            let len = f.metadata()?.len();
            if len == 0 {
                return Ok(false);
            }
            f.seek(SeekFrom::End(-1))?;
            let mut buf = [0_u8; 1];
            f.read_exact(&mut buf)?;
            Ok(buf[0] != b'\n')
        })
        .unwrap_or(false);
    let mut payload = String::new();
    if needs_leading_newline {
        payload.push('\n');
    }
    payload.push_str(&record.to_json());
    payload.push('\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(payload.as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[must_use]
pub fn read_jsonl(path: &Path) -> Vec<JsonValue> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = parse_json(trimmed)
            && val.as_object().is_some()
        {
            out.push(val);
        }
    }
    out
}

#[must_use]
pub fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
    )
}

fn path_matches_scope_entry(rel_path: &str, spec: &str) -> bool {
    let norm_spec = spec.trim().trim_start_matches("./").trim_end_matches('/');
    if norm_spec.is_empty() {
        return false;
    }
    rel_path == norm_spec
        || rel_path.starts_with(&format!("{norm_spec}/"))
        || glob_matches(norm_spec, rel_path)
        || glob_match(norm_spec, rel_path)
}

fn porcelain_rel_path(line: &str) -> &str {
    let raw = line.get(3..).unwrap_or("").trim();
    raw.rsplit_once(" -> ")
        .map_or(raw, |(_, dst)| dst.trim())
        .trim_matches('"')
}

#[must_use]
pub fn tree_id_scoped(
    root: &Path,
    include_globs: &[String],
    exclude_paths: &[String],
    skip_untracked_outside_includes: bool,
) -> String {
    let Some(head_tree) = run_git(root, &["rev-parse", "--verify", "HEAD^{tree}"]) else {
        return String::from(NO_TREE);
    };
    let status = run_git(root, &["status", "--porcelain=v1", "-uall"]).unwrap_or_default();
    let mut material = Vec::new();
    material.extend_from_slice(head_tree.as_bytes());
    material.push(b'\n');
    for line in status.lines() {
        let code = line.get(0..2).unwrap_or("");
        let path_part = porcelain_rel_path(line);
        if path_part.is_empty()
            || path_part == STATE_DIR
            || path_part.starts_with(&format!("{STATE_DIR}/"))
            || exclude_paths
                .iter()
                .any(|ex| path_matches_scope_entry(path_part, ex))
        {
            continue;
        }
        if !include_globs.is_empty() {
            if !include_globs
                .iter()
                .any(|inc| path_matches_scope_entry(path_part, inc))
            {
                continue;
            }
        } else if skip_untracked_outside_includes && code == "??" {
            continue;
        }
        material.extend_from_slice(line.as_bytes());
        material.push(b'\0');
        let file_path = root.join(path_part);
        if let Ok(bytes) = fs::read(&file_path) {
            material.extend_from_slice(&bytes);
        }
        material.push(b'\0');
    }
    let hex = sha256_hex(&material);
    hex.chars().take(40).collect()
}

#[must_use]
pub fn tree_id(root: &Path) -> String {
    tree_id_scoped(root, &[], &[], false)
}

fn env_non_empty(name: &str) -> Option<String> {
    let val = env::var(name).ok()?;
    (!val.is_empty()).then_some(val)
}

fn env_non_empty_or(name: &str, default: &str) -> String {
    env_non_empty(name).unwrap_or_else(|| default.to_owned())
}

fn is_truthy_ci(v: &str) -> bool {
    !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
}

#[must_use]
pub fn run_stamp(root: &Path, tree: Option<&str>) -> Vec<(String, JsonValue)> {
    let run_val = env_non_empty_or(RUN_ENV, NO_RUN);
    let tree_val = tree.map_or_else(|| tree_id(root), str::to_owned);
    vec![
        (String::from("at"), JsonValue::Str(now_utc_iso())),
        (String::from("run"), JsonValue::Str(run_val)),
        (String::from("tree"), JsonValue::Str(tree_val)),
    ]
}

#[must_use]
pub fn is_ci() -> bool {
    env::var("CI").ok().as_deref().is_some_and(is_truthy_ci)
}

#[must_use]
pub fn is_hex_commit(s: &str) -> bool {
    (40..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[must_use]
pub fn base_commit_with_env(
    root: &Path,
    explicit_base: Option<&str>,
    gh_event_name: Option<&str>,
    gh_base_ref: Option<&str>,
) -> Option<String> {
    let head = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let candidates: Vec<String> =
        if let Some(b) = explicit_base.map(str::trim).filter(|s| !s.is_empty()) {
            let mut explicit = vec![b.to_owned()];
            if !b.starts_with("origin/") && !is_hex_commit(b) {
                explicit.push(format!("origin/{b}"));
            }
            explicit
        } else {
            let mut list = Vec::new();
            if matches!(gh_event_name, Some("pull_request" | "pull_request_target"))
                && let Some(bref) = gh_base_ref.map(str::trim).filter(|s| !s.is_empty())
            {
                let clean = bref.strip_prefix("refs/heads/").unwrap_or(bref);
                if !clean.starts_with("origin/") {
                    list.push(format!("origin/{clean}"));
                }
                list.push(clean.to_owned());
            }
            for def in default_branch_candidates(root) {
                if !list.contains(&def) {
                    list.push(def);
                }
            }
            list
        };
    for branch in candidates {
        let Some(mb) = run_git(root, &["merge-base", "HEAD", &branch]) else {
            continue;
        };
        if let Some(ref h) = head
            && (h == &branch || h == branch.strip_prefix("origin/").unwrap_or(&branch))
        {
            return run_git(root, &["rev-parse", "HEAD~1"]);
        }
        return Some(mb);
    }
    run_git(root, &["rev-parse", "HEAD~1"])
}

#[must_use]
pub fn base_commit(root: &Path, explicit_base: Option<&str>) -> Option<String> {
    let gh_event = env_non_empty("GITHUB_EVENT_NAME");
    let gh_base = env_non_empty("GITHUB_BASE_REF");
    base_commit_with_env(root, explicit_base, gh_event.as_deref(), gh_base.as_deref())
}

fn default_branch_candidates(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    if let Some(remote_head) = run_git(
        root,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) && !remote_head.is_empty()
    {
        push_unique(remote_head);
    }
    if let Ok(binding) = fs::read_to_string(root.join(BINDING_PATH)) {
        for line in binding.lines() {
            if let Some(rest) = line.trim().strip_prefix("- Default branch:") {
                let name = rest.trim().trim_matches('`');
                if !name.is_empty() && !name.starts_with('<') {
                    push_unique(format!("origin/{name}"));
                    push_unique(name.to_owned());
                }
            }
        }
    }
    if let Ok(cfg) = RatchetConfig::load(&root.join(CONFIG_FILENAME))
        && !cfg.project.default_branch.is_empty()
    {
        let name = &cfg.project.default_branch;
        push_unique(format!("origin/{name}"));
        push_unique(name.clone());
    }
    for fallback in ["main", "master"] {
        push_unique(format!("origin/{fallback}"));
        push_unique(fallback.to_owned());
    }
    out
}

#[must_use]
pub fn is_adoption(root: &Path, base: &str) -> bool {
    let binding_spec = format!("{base}:{BINDING_PATH}");
    let config_spec = format!("{base}:{CONFIG_FILENAME}");
    run_git(root, &["show", &binding_spec]).is_none()
        && run_git(root, &["show", &config_spec]).is_none()
}

#[must_use]
pub fn markdown_section(doc: &str, heading: &str) -> String {
    let mut inside = false;
    let mut out = Vec::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed == heading {
            inside = true;
            continue;
        }
        if inside {
            if trimmed.starts_with("## ") {
                break;
            }
            out.push(line);
        }
    }
    out.join("\n")
}

#[must_use]
pub fn markdown_has_section(doc: &str, heading: &str) -> bool {
    doc.lines().any(|line| line.trim() == heading)
}

#[must_use]
pub fn markdown_bullets(section: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in section.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- ")
            && let Some((k, v)) = rest.split_once(':')
        {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

#[must_use]
pub fn markdown_ticked(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let span = &after[..end];
        if !span.is_empty() {
            out.push(span.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownTable {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

fn split_table_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') {
        return None;
    }
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));
    let cells: Vec<String> = inner.split('|').map(|c| c.trim().to_owned()).collect();
    if cells.is_empty() { None } else { Some(cells) }
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.bytes().all(|b| matches!(b, b'-' | b':' | b' '))
        })
}

#[must_use]
pub fn markdown_tables(section: &str) -> Vec<MarkdownTable> {
    let lines: Vec<&str> = section.lines().collect();
    let mut tables = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() {
        if let Some(header) = split_table_row(lines[i])
            && let Some(sep) = split_table_row(lines[i + 1])
            && is_separator_row(&sep)
            && sep.len() == header.len()
        {
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len() {
                if let Some(row) = split_table_row(lines[i])
                    && row.len() == header.len()
                {
                    rows.push(row);
                    i += 1;
                } else {
                    break;
                }
            }
            tables.push(MarkdownTable { header, rows });
            continue;
        }
        i += 1;
    }
    tables
}

#[must_use]
pub fn shell_split(cmd: &str) -> Vec<String> {
    enum Quote {
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<Quote> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(Quote::Single) => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some(Quote::Double) => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`')
                    {
                        cur.push(next);
                        chars.next();
                    } else {
                        cur.push(ch);
                    }
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '\'' => {
                    quote = Some(Quote::Single);
                    in_word = true;
                }
                '"' => {
                    quote = Some(Quote::Double);
                    in_word = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                        in_word = true;
                    }
                }
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                c => {
                    cur.push(c);
                    in_word = true;
                }
            },
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, ti));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn expand_tilde_with_home(raw: &str, home: Option<std::ffi::OsString>) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        match home {
            Some(h) => PathBuf::from(h).join(rest),
            None => PathBuf::from(raw),
        }
    } else if raw == "~" {
        home.map_or_else(|| PathBuf::from(raw), PathBuf::from)
    } else {
        PathBuf::from(raw)
    }
}

#[must_use]
pub fn expand_glob_paths(root: &Path, raw: &str) -> Vec<PathBuf> {
    let expanded = expand_tilde_with_home(raw, env::var_os("HOME"));
    let full = if expanded.is_absolute() {
        expanded
    } else {
        root.join(expanded)
    };
    let raw_str = full.to_string_lossy();
    if !raw_str.contains('*') && !raw_str.contains('?') {
        return if full.symlink_metadata().is_ok() {
            vec![full]
        } else {
            Vec::new()
        };
    }
    let mut base = PathBuf::new();
    let mut segments: Vec<String> = Vec::new();
    for comp in full.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => base.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => segments.push(String::from("..")),
            Component::Normal(s) => segments.push(s.to_string_lossy().into_owned()),
        }
    }
    if base.as_os_str().is_empty() {
        base.push(".");
    }
    let mut current = vec![base];
    for seg in segments {
        let mut next = Vec::new();
        for dir in &current {
            if seg == "**" {
                collect_dirs_recursive(dir, &mut next);
            } else if seg.contains('*') || seg.contains('?') {
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if glob_match(&seg, &name) {
                            next.push(entry.path());
                        }
                    }
                }
            } else {
                let candidate = dir.join(&seg);
                if candidate.symlink_metadata().is_ok() {
                    next.push(candidate);
                }
            }
        }
        next.sort();
        next.dedup();
        current = next;
    }
    current
}

fn collect_dirs_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    out.push(dir.to_path_buf());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if let Ok(meta) = entry.path().symlink_metadata()
            && meta.is_dir()
        {
            collect_dirs_recursive(&entry.path(), out);
        }
    }
}

// ============================================================================
// 1. CI JOBS (`ratchet ci jobs`)
// ============================================================================

#[cfg(test)]
#[allow(clippy::unnecessary_wraps)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
    use std::thread;
    use std::time::Duration;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!(
                "ratchet-ci-ops-{label}-{}-{seq}",
                std::process::id()
            ));
            assert!(fs::create_dir_all(&dir).is_ok());
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let full = self.path.join(rel);
            let _ = full.parent().map(fs::create_dir_all);
            assert!(fs::write(&full, content).is_ok());
            full
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn git_ok(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Ratchet Test")
            .env("GIT_AUTHOR_EMAIL", "test@ratchet.local")
            .env("GIT_COMMITTER_NAME", "Ratchet Test")
            .env("GIT_COMMITTER_EMAIL", "test@ratchet.local")
            .output();
        out.ok()
            .map(|o| {
                assert!(o.status.success());
                String::from_utf8_lossy(&o.stdout).trim().to_owned()
            })
            .unwrap_or_default()
    }

    fn init_git_repo(dir: &TempDir) -> String {
        git_ok(dir.path(), &["init", "-b", "main"]);
        dir.write(
            BINDING_PATH,
            "# Binding\n\n## Speed\n- Default branch: main\n- Shards: 4\n",
        );
        dir.write("README.md", "hello\n");
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "initial"]);
        git_ok(dir.path(), &["rev-parse", "HEAD"])
    }

    #[test]
    fn iso_instant_parsing_and_formatting_round_trip() {
        let micros = parse_iso_instant_micros("2026-04-15T12:30:45Z");
        assert!(micros.is_some());
        assert!(micros.is_some_and(|m| {
            assert_eq!(format_epoch_utc_iso(m / 1_000_000), "2026-04-15T12:30:45Z");
            true
        }));
        let with_tz = parse_iso_instant_micros("2026-04-15T14:30:45.250+02:00");
        assert_eq!(with_tz, micros.map(|m| m + 250_000));
        assert!(parse_iso_instant_micros("not-a-timestamp").is_none());
        assert!(parse_iso_instant_micros("2026-02-30T00:00:00Z").is_none());
    }

    #[test]
    fn json_stream_parses_paginated_documents() {
        let docs = parse_json_stream("[{\"a\":1}]\n[{\"b\":2}]");
        assert_eq!(docs.as_ref().map(Vec::len), Some(2));
        assert!(parse_json_stream("").is_none());
        assert!(parse_json_stream("{broken").is_none());
    }

    #[test]
    fn shell_split_and_glob_match_edge_cases() {
        assert_eq!(
            shell_split("just 'run one' \"two\\\"three\" four"),
            vec!["just", "run one", "two\"three", "four"]
        );
        assert!(glob_match("*.jsonl", "timing.jsonl"));
        assert!(!glob_match("*.jsonl", "timing.json"));
        assert!(glob_match("a?c", "abc"));
    }

    #[test]
    fn ci_jobs_shape_tier1_and_tier2_from_justfile() {
        let dir = TempDir::new("jobs");
        dir.write(
            BINDING_PATH,
            "\
# Binding

## Gates
| Gate | Tool |
| --- | --- |
| `idle-gate` | `later: no deploy yet` |
| `lint` | `ruff` |

## Speed
- Shards: 3
- Bite shards: 2
",
        );
        dir.write(
            "justfile",
            "\
tier1_gates := \"lint test bite idle-gate\"
tier1_sharded := \"test bite\"
tier1_jobs := \"test bite rest\"
tier2_gates := \"mutation audit\"
tier2_sharded := \"mutation\"

idle-gate:
    @echo 'later: no deploy yet'
",
        );
        assert!(shape_ci_jobs(dir.path(), false).is_ok_and(|shape| {
            assert_eq!(shape.count, 3);
            assert_eq!(shape.short, vec!["rest"]);
            assert_eq!(shape.long, vec!["test", "bite"]);
            assert_eq!(shape.matrix.len(), 5);
            assert_eq!(shape.notices.len(), 1);
            let gh = shape.to_github_output();
            assert!(gh.contains("count=3\n"));
            assert!(gh.contains("list=[1,2,3]\n"));
            assert!(gh.contains("tier1=[\"rest\"]\n"));
            assert!(gh.contains("tier1_long=[\"test\",\"bite\"]\n"));
            true
        }));

        assert!(shape_ci_jobs(dir.path(), true).is_ok_and(|deep| {
            assert_eq!(deep.tier, "tier2");
            assert_eq!(deep.short, vec!["audit"]);
            assert_eq!(deep.long, vec!["mutation"]);
            assert_eq!(deep.matrix.len(), 3);
            true
        }));
    }

    #[test]
    fn ci_jobs_rejects_invalid_job_lists_and_falls_back_to_ratchet_toml() {
        let dir = TempDir::new("jobs-invalid");
        dir.write(BINDING_PATH, "## Speed\n- Shards: 2\n");
        dir.write(
            "justfile",
            "tier1_gates := \"a b\"\ntier1_sharded := \"\"\ntier1_jobs := \"a\"\n",
        );
        let err = shape_ci_jobs(dir.path(), false);
        assert!(err.is_err());

        let dir_toml = TempDir::new("jobs-toml");
        dir_toml.write(
            CONFIG_FILENAME,
            "\
[project]
name = \"demo\"
schema_version = 1

[[gate]]
name = \"lint\"
question = \"Clean?\"
tier = \"1\"
command = \"echo ok\"

[[gate]]
name = \"test\"
question = \"Passes?\"
tier = \"1\"
command = \"echo ok\"
shards = 2
",
        );
        assert!(shape_ci_jobs(dir_toml.path(), false).is_ok_and(|shape| {
            assert_eq!(shape.count, 2);
            assert_eq!(shape.short, vec!["lint"]);
            assert_eq!(shape.long, vec!["test"]);
            assert_eq!(shape.matrix.len(), 2);
            true
        }));
    }

    #[test]
    fn ci_jobs_run_group_and_alone() {
        let dir = TempDir::new("jobs-run");
        dir.write(
            "justfile",
            "tier1_gates := \"g1 g2\"\ntier1_sharded := \"\"\ntier1_jobs := \"fast=g1,g2\"\n",
        );
        assert!(
            run_ci_job(&CiRunJobOptions {
                root: dir.path().to_path_buf(),
                name: String::from("fast"),
                deep: false,
                runner: String::from("echo"),
                jobs: Some(2),
                report: Some(PathBuf::from("timing.jsonl")),
            })
            .is_ok_and(|out| {
                assert_eq!(out.exit_code, 0);
                assert!(out.stdout.contains("parallel: g1: green in"));
                assert!(out.stdout.contains("parallel: g2: green in"));
                true
            })
        );
        let records = read_jsonl(&dir.path().join("timing.jsonl"));
        assert_eq!(records.len(), 3);
    }

    #[test]
    fn budget_times_command_records_jsonl_and_sets_ceiling() {
        let dir = TempDir::new("budget");
        let report = PathBuf::from("timing.jsonl");
        let thresholds = PathBuf::from(THRESHOLDS_PATH);
        dir.write(
            THRESHOLDS_PATH,
            "[ceilings.seconds]\nfast = 10\ntight = 0.0001\n[ceilings.work.fast]\nitems = 5\n",
        );
        let mut child_out = Vec::new();
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("fast"),
                    file: thresholds.clone(),
                    report: Some(report.clone()),
                    tier: Some(String::from("tier1")),
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: None,
                    command: Some(vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("echo 'ratchet-work: items 3'"),
                    ]),
                },
                &mut child_out,
            )
            .is_ok_and(|res| {
                assert_eq!(res.exit_code, 0);
                assert!(
                    res.lines
                        .iter()
                        .any(|l| l.contains("fast took") && l.contains("green"))
                );
                assert!(
                    res.lines
                        .iter()
                        .any(|l| l.contains("work fast.items was 3"))
                );
                true
            })
        );

        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("tight"),
                    file: thresholds.clone(),
                    report: None,
                    tier: None,
                    over: OverPolicy::Report,
                    work: Vec::new(),
                    set_headroom: None,
                    command: Some(vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("sleep 0.02"),
                    ]),
                },
                &mut child_out,
            )
            .is_ok_and(|over_report| {
                assert_eq!(over_report.exit_code, 0);
                assert!(
                    over_report
                        .lines
                        .iter()
                        .any(|l| l.contains("::warning title=ratchet-budget::"))
                );
                true
            })
        );

        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("tight"),
                    file: thresholds.clone(),
                    report: None,
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: None,
                    command: Some(vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("sleep 0.02"),
                    ]),
                },
                &mut child_out,
            )
            .is_ok_and(|over_block| {
                assert_eq!(over_block.exit_code, 1);
                true
            })
        );
    }

    #[test]
    fn budget_set_ceiling_from_five_green_runs_and_skips_bite() {
        let dir = TempDir::new("budget-set");
        let report = PathBuf::from("timing.jsonl");
        let thresholds = PathBuf::from(THRESHOLDS_PATH);
        let mut child_out = Vec::new();
        for secs in [1.0, 2.0, 2.5, 3.0] {
            assert!(
                append_jsonl(
                    &dir.path().join(&report),
                    &JsonValue::Object(vec![
                        (String::from("key"), JsonValue::Str(String::from("lint"))),
                        (String::from("seconds"), json_f64(secs)),
                        (
                            String::from("status"),
                            JsonValue::Str(String::from("unbounded")),
                        ),
                        (String::from("exit"), JsonValue::I64(0)),
                    ]),
                )
                .is_ok()
            );
        }
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("lint"),
                    file: thresholds.clone(),
                    report: Some(report.clone()),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(DEFAULT_HEADROOM),
                    command: None,
                },
                &mut child_out,
            )
            .is_ok_and(|too_few| {
                assert!(
                    too_few
                        .lines
                        .iter()
                        .any(|l| l.contains("needs 5 green runs"))
                );
                true
            })
        );

        assert!(
            append_jsonl(
                &dir.path().join(&report),
                &JsonValue::Object(vec![
                    (String::from("key"), JsonValue::Str(String::from("lint"))),
                    (String::from("seconds"), json_f64(4.0)),
                    (
                        String::from("status"),
                        JsonValue::Str(String::from("unbounded")),
                    ),
                    (String::from("exit"), JsonValue::I64(0)),
                ]),
            )
            .is_ok()
        );
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("lint"),
                    file: thresholds.clone(),
                    report: Some(report.clone()),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(DEFAULT_HEADROOM),
                    command: None,
                },
                &mut child_out,
            )
            .is_ok_and(|set_res| {
                assert_eq!(set_res.exit_code, 0);
                assert!(
                    set_res
                        .lines
                        .iter()
                        .any(|l| l.contains("ceilings.seconds.lint set to 5"))
                );
                true
            })
        );
        let written = fs::read_to_string(dir.path().join(THRESHOLDS_PATH)).unwrap_or_default();
        assert!(written.contains("lint = 5"));

        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from(PROOF_GATE),
                    file: thresholds,
                    report: Some(report),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(DEFAULT_HEADROOM),
                    command: None,
                },
                &mut child_out,
            )
            .is_ok_and(|bite_res| {
                assert!(bite_res.lines.iter().any(|l| l.contains("--set skips it")));
                true
            })
        );
    }

    #[test]
    fn forge_runs_tip_answer_speaks_ci_and_loop() {
        let dir = TempDir::new("forge");
        let sha1 = init_git_repo(&dir);
        dir.write("a.txt", "v2\n");
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "second commit"]);
        let sha2 = git_ok(dir.path(), &["rev-parse", "HEAD"]);

        let runs_json = format!(
            r#"{{"total_count":1,"workflow_runs":[{{"id":42,"event":"push","status":"completed","conclusion":"success","head_sha":"{sha1}","created_at":"2026-04-15T10:00:00Z","html_url":"https://example.test/runs/42","head_repository":{{"full_name":"org/repo"}}}}]}}"#
        );
        assert_eq!(
            evaluate_on_tip(&runs_json, dir.path(), "HEAD", "org/repo", false),
            "green"
        );
        assert_eq!(
            evaluate_on_tip("not-json", dir.path(), "HEAD", "org/repo", true),
            "red"
        );

        let (line, ans) = build_deep_answer(&runs_json, dir.path(), "HEAD", "org/repo", &[]);
        assert!(asks_deep_start(&line, &ans));
        let rendered = format_deep_answer_json(&ans);
        assert!(rendered.contains(&sha1));

        let spoken = format_speaks(&line, &ans, &sha2, DeepState::Red);
        assert!(spoken.contains("deep: red at"));
        assert!(spoken.contains("second commit"));
        assert!(!spoken.contains("initial"));

        let pull = PullSpec {
            number: 7,
            sha: sha2.clone(),
            branch: String::from("feat/x"),
            base: String::from("main"),
            repository: String::from("org/repo"),
        };
        let pulls_ok = format!(
            r#"[{{"number":7,"state":"open","head":{{"ref":"feat/x","sha":"{sha2}","repo":{{"full_name":"org/repo"}}}},"base":{{"ref":"main"}}}}]"#
        );
        let ci_runs = format!(
            r#"{{"total_count":1,"workflow_runs":[{{"id":99,"event":"pull_request","path":".github/workflows/ci.yml","status":"completed","conclusion":"success","head_sha":"{sha2}","head_branch":"feat/x","created_at":"2026-04-15T11:00:00Z","head_repository":{{"full_name":"org/repo"}},"pull_requests":[{{"number":7,"base":{{"ref":"main"}}}}]}}]}}"#
        );
        assert_eq!(
            evaluate_forge_ci(&pull, &ci_runs, Some(&pulls_ok), Some("[]")),
            Vec::new()
        );
        let retargeted = evaluate_forge_ci(
            &pull,
            &ci_runs,
            Some(&pulls_ok),
            Some(r#"[{"event":"base_ref_changed"}]"#),
        );
        assert_eq!(retargeted.len(), 1);
        assert_eq!(retargeted[0].code, "retargeted");
        assert!(retargeted[0].owner);
        let rep = format_forge_ci_report(&pull, &retargeted);
        assert!(rep.contains("<!-- ratchet:merge -->"));

        dir.write(THRESHOLDS_PATH, "[ceilings.loop]\nci_seconds = 30\n");
        let wf = dir.write(
            ".github/workflows/ci.yml",
            "jobs:\n  tier0:\n    runs-on: ubuntu-latest\n  tier1:\n    needs: tier0\n    runs-on: ubuntu-latest\n",
        );
        let jobs_ok = r#"{"total_count":2,"jobs":[{"name":"tier0","status":"completed","conclusion":"success","created_at":"2026-04-15T10:00:00Z","started_at":"2026-04-15T10:00:01Z","completed_at":"2026-04-15T10:00:10Z"},{"name":"tier1 (lint)","status":"completed","conclusion":"success","created_at":"2026-04-15T10:00:10Z","started_at":"2026-04-15T10:00:11Z","completed_at":"2026-04-15T10:00:25Z"}]}"#;
        let loop_res = evaluate_forge_loop(
            &ForgeLoopOptions {
                root: dir.path().to_path_buf(),
                workflow: wf.clone(),
                jobs_status: 0,
                artifacts: None,
                place: String::from("pull-request"),
                report: Some(PathBuf::from("loop.jsonl")),
            },
            Some(jobs_ok),
        );
        assert_eq!(loop_res.exit_code, 0);
        assert!(
            loop_res
                .lines
                .iter()
                .any(|l| l.contains("loop: within: 23.0s of 30s"))
        );

        let jobs_slow = r#"{"total_count":1,"jobs":[{"name":"tier0","status":"completed","conclusion":"success","created_at":"2026-04-15T10:00:00Z","started_at":"2026-04-15T10:00:00Z","completed_at":"2026-04-15T10:01:00Z"}]}"#;
        let slow_pr = evaluate_forge_loop(
            &ForgeLoopOptions {
                root: dir.path().to_path_buf(),
                workflow: wf,
                jobs_status: 0,
                artifacts: None,
                place: String::from("pull-request"),
                report: None,
            },
            Some(jobs_slow),
        );
        assert_eq!(slow_pr.exit_code, 1);
        assert!(
            slow_pr
                .lines
                .iter()
                .any(|l| l.contains("loop: over: 60.0s of 30s"))
        );
    }

    #[test]
    fn already_proven_record_select_and_judge_end_to_end() {
        let dir = TempDir::new("proven");
        let base_sha = init_git_repo(&dir);
        git_ok(dir.path(), &["checkout", "-b", "feat/pr"]);
        dir.write("feature.txt", "new feature\n");
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "feat"]);
        let pr_sha = git_ok(dir.path(), &["rev-parse", "HEAD"]);
        git_ok(dir.path(), &["checkout", "main"]);
        git_ok(
            dir.path(),
            &["merge", "--no-ff", "feat/pr", "-m", "merge pr"],
        );

        let proven_path = dir.path().join("proven.json");
        record_already_proven(dir.path(), &proven_path, None);
        let proven_raw = fs::read_to_string(&proven_path).unwrap_or_default();
        assert!(parse_json(&proven_raw).is_ok_and(|proven_json| {
            assert_eq!(
                proven_json.get("base").and_then(JsonValue::as_str),
                Some(base_sha.as_str())
            );
            assert_eq!(
                proven_json.get("head").and_then(JsonValue::as_str),
                Some(pr_sha.as_str())
            );
            true
        }));

        let run_obj = format!(
            r#"{{"id":777,"repository":{{"full_name":"org/repo"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{pr_sha}","created_at":"2026-04-15T10:00:00Z","pull_requests":[{{"base":{{"ref":"main"}}}}]}}"#
        );
        let runs_payload = format!(r#"{{"workflow_runs":[{run_obj}]}}"#);
        let sel_out = dir.path().join("sel.out");
        let sel_line = select_already_proven(
            &AlreadyProvenSelectOptions {
                root: dir.path().to_path_buf(),
                repository: String::from("org/repo"),
                base_branch: String::from("main"),
                attempt: String::from("1"),
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                head: None,
                output: Some(sel_out.clone()),
            },
            Some(&runs_payload),
        );
        assert_eq!(sel_line, "already_proven: candidate 777");
        let sel_kv = fs::read_to_string(&sel_out).unwrap_or_default();
        assert_eq!(sel_kv, "run_id=777\n");

        let run_file = dir.write("run.json", &run_obj);
        let timings_dir = dir.path().join("timings");
        assert!(fs::create_dir_all(&timings_dir).is_ok());
        dir.write(
            "timings/tier0.jsonl",
            r#"{"key":"tier0","seconds":1.2,"status":"green","exit":0,"run":"777"}"#,
        );
        let judge_out = dir.path().join("judge.out");
        let judge_line = judge_already_proven(&AlreadyProvenJudgeOptions {
            root: dir.path().to_path_buf(),
            repository: String::from("org/repo"),
            attempt: String::from("1"),
            run_path: run_file,
            proven_path,
            timings_dir,
            head: None,
            max_age: 3600.0,
            now: Some(String::from("2026-04-15T10:10:00Z")),
            output: Some(judge_out.clone()),
        });
        assert!(judge_line.starts_with("already_proven: skip: PR run 777"));
        let judge_kv = fs::read_to_string(&judge_out).unwrap_or_default();
        assert_eq!(judge_kv, "skip=true\n");
    }

    #[test]
    fn cache_restore_measures_bytes_and_writes_jsonl() {
        let dir = TempDir::new("cache");
        dir.write("cache_a/one.bin", "12345");
        dir.write("cache_a/sub/two.bin", "67890");
        let report = PathBuf::from("timing.jsonl");
        let res = run_cache_restore(&CacheRestoreOptions {
            root: dir.path().to_path_buf(),
            report: Some(report.clone()),
            hit: Some(String::from("true")),
            paths: vec![String::from("cache_a")],
        });
        assert_eq!(res.bytes, 10);
        assert!(res.line.contains("restored 10 bytes (cache_a)"));
        let records = read_jsonl(&dir.path().join(&report));
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].get("kind").and_then(JsonValue::as_str),
            Some("cache-restore")
        );
        assert_eq!(
            records[0].get("hit").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            records[0].get("bytes").and_then(JsonValue::as_u64),
            Some(10)
        );

        let miss = run_cache_restore(&CacheRestoreOptions {
            root: dir.path().to_path_buf(),
            report: None,
            hit: Some(String::new()),
            paths: vec![String::from("missing_dir")],
        });
        assert_eq!(miss.bytes, 0);
        assert!(miss.line.contains("cold miss"));
    }

    #[test]
    fn shared_report_produces_and_coordinates_failures() {
        let dir = TempDir::new("report");
        let ok = run_shared_report(&ReportOptions {
            root: dir.path().to_path_buf(),
            name: String::from("suite"),
            reader: None,
            produce: Some(String::from("sh -c 'echo ok > out.txt'")),
            path: Some(String::from("out.txt")),
            reuse_tree: false,
        });
        assert_eq!(ok.exit_code, 0);
        assert_eq!(ok.stdout, "out.txt\n");

        let fail = run_shared_report(&ReportOptions {
            root: dir.path().to_path_buf(),
            name: String::from("broken"),
            reader: None,
            produce: Some(String::from("sh -c 'echo boom >&2; exit 3'")),
            path: None,
            reuse_tree: false,
        });
        assert_eq!(fail.exit_code, 1);
        assert!(fail.stderr.contains("boom"));
        assert!(fail.stderr.contains("exited 3"));
    }

    #[test]
    fn red_gates_parses_parallel_logs_and_jsonl() {
        let parallel_log = "\
==> lint <==
all good
parallel: lint: green in 0.4s
==> test <==
assertion failed at line 42
parallel: test: red (exit 1) in 2.3s
";
        assert!(format_red_gates(parallel_log, 40).is_some_and(|text| {
            assert!(text.contains("==> test <=="));
            assert!(text.contains("assertion failed at line 42"));
            assert!(!text.contains("==> lint <=="));
            true
        }));
        let all_green = "==> lint <==\nparallel: lint: green in 0.1s\n";
        assert!(format_red_gates(all_green, 40).is_none());

        let jsonl = "\
{\"key\":\"lint\",\"status\":\"green\",\"exit\":0}
{\"key\":\"types\",\"status\":\"red\",\"exit\":1}
{\"key\":\"slow\",\"status\":\"green\",\"exit\":0,\"over\":true}
";
        let from_jsonl = format_red_gates(jsonl, 40);
        assert_eq!(from_jsonl.as_deref(), Some("types\nslow"));
    }

    #[test]
    fn changed_resolves_base_and_handles_adoption() {
        let dir = TempDir::new("changed");
        let base = init_git_repo(&dir);
        git_ok(dir.path(), &["checkout", "-b", "feat/c"]);
        dir.write("changed.txt", "v2\n");
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "feat"]);

        let out_file = dir.path().join("seen_base.txt");
        let res = run_changed(&ChangedOptions {
            root: dir.path().to_path_buf(),
            command: vec![
                String::from("sh"),
                String::from("-c"),
                format!(
                    "printf '%s|%s' \"$1\" \"$RATCHET_BASE\" > {}",
                    out_file.display()
                ),
                String::from("_"),
                String::from("{base}"),
            ],
        });
        assert_eq!(res.exit_code, 0);
        let recorded = fs::read_to_string(&out_file).unwrap_or_default();
        assert_eq!(recorded, format!("{base}|{base}"));
    }

    #[test]
    fn with_service_boots_probes_and_tears_down_cleanly() {
        let dir = TempDir::new("service");
        let marker = dir.path().join("probed.txt");
        let boot_script = dir.write(
            "server.py",
            "\
import http.server, os, socketserver, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'ok')
    def log_message(self, *args):
        pass
socketserver.TCPServer.allow_reuse_address = True
with socketserver.TCPServer(('127.0.0.1', port), H) as httpd:
    httpd.serve_forever()
",
        );
        let res = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("python3 {} {{port}}", boot_script.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 10.0,
            env_pairs: vec![(String::from("CUSTOM_TOKEN"), String::from("hello-{port}"))],
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("sh"),
                String::from("-c"),
                format!(
                    "printf '%s|%s' \"$RATCHET_READY\" \"$CUSTOM_TOKEN\" > {}",
                    marker.display()
                ),
            ],
        });
        assert_eq!(res.exit_code, 0, "problems: {:?}", res.problems);
        let content = fs::read_to_string(&marker).unwrap_or_default();
        assert!(content.starts_with("http://127.0.0.1:"));
        assert!(content.contains("|hello-"));

        let refuse_ok = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from(
                "sh -c 'if [ -z \"$SECRET_KEY\" ]; then echo missing SECRET_KEY >&2; exit 2; fi'",
            ),
            ready: String::from("http://127.0.0.1:{port}/"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: vec![String::from("SECRET_KEY")],
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(refuse_ok.exit_code, 0, "problems: {:?}", refuse_ok.problems);

        let timeout_fail = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("sleep 5"),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 0.2,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(timeout_fail.exit_code, 1);
        assert!(
            timeout_fail
                .problems
                .iter()
                .any(|p| p.contains("did not answer within"))
        );
    }

    #[test]
    fn shared_report_binding_validation_and_already_proven_edge_cases() {
        let dir = TempDir::new("report-binding");
        dir.write(
            BINDING_PATH,
            "\
# Binding

## Shared reports

| Report | Producer | Paths | Readers | Judged by |
| --- | --- | --- | --- | --- |
| `suite-report` | `just produce-suite` | `out/report.xml` | `just test`, `just cov` | `just test` |
",
        );
        let binding = fs::read_to_string(dir.path().join(BINDING_PATH)).unwrap_or_default();
        assert!(parse_shared_reports(Some(&binding)).is_ok_and(|parsed| {
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].name, "suite-report");
            true
        }));

        let bad_reader = run_shared_report(&ReportOptions {
            root: dir.path().to_path_buf(),
            name: String::from("suite-report"),
            reader: Some(String::from("unknown")),
            produce: None,
            path: None,
            reuse_tree: false,
        });
        assert_eq!(bad_reader.exit_code, 2);
        assert!(bad_reader.stderr.contains("is not one of its readers"));

        let bad_path = run_shared_report(&ReportOptions {
            root: dir.path().to_path_buf(),
            name: String::from("suite-report"),
            reader: Some(String::from("test")),
            produce: None,
            path: Some(String::from("other.xml")),
            reuse_tree: false,
        });
        assert_eq!(bad_path.exit_code, 2);

        let dir_adopt = TempDir::new("adopt");
        git_ok(dir_adopt.path(), &["init", "-b", "main"]);
        dir_adopt.write("README.md", "v1\n");
        git_ok(dir_adopt.path(), &["add", "."]);
        git_ok(dir_adopt.path(), &["commit", "-m", "base without binding"]);
        git_ok(dir_adopt.path(), &["checkout", "-b", "feat/adopt"]);
        dir_adopt.write(BINDING_PATH, "# Binding\n");
        git_ok(dir_adopt.path(), &["add", "."]);
        git_ok(dir_adopt.path(), &["commit", "-m", "add binding"]);
        let adopt_res = run_changed(&ChangedOptions {
            root: dir_adopt.path().to_path_buf(),
            command: vec![String::from("false")],
        });
        assert_eq!(adopt_res.exit_code, 0);
        assert!(
            adopt_res
                .message
                .as_deref()
                .is_some_and(|m| m.contains("holds no"))
        );

        let sel_bad_attempt = select_already_proven(
            &AlreadyProvenSelectOptions {
                root: dir_adopt.path().to_path_buf(),
                repository: String::from("org/repo"),
                base_branch: String::from("main"),
                attempt: String::from("2"),
                max_age: 3600.0,
                now: None,
                head: None,
                output: None,
            },
            Some("{}"),
        );
        assert_eq!(sel_bad_attempt, "already_proven: run: attempt is not 1");
    }

    #[test]
    fn shared_helpers_cover_time_json_globs_justfile_and_markdown() {
        assert!(now_epoch_micros() > 0);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2025, 2), 28);
        assert_eq!(days_in_month(2025, 1), 31);
        assert_eq!(days_in_month(2025, 4), 30);
        assert_eq!(days_in_month(2025, 13), 0);
        assert!(parse_iso_instant_micros("2024-02-29T23:59:59-05:30").is_some());
        assert!(parse_iso_instant_micros("2024-01-01T00:00:00.123456Z").is_some());
        for bad in [
            "short",
            "2024/01/01T00:00:00Z",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00.1234567Z",
            "2024-01-01T00:00:00X",
            "2024-01-01T00:00:00*01:00",
            "2024-01-01T00:00:00+01-00",
            "2024-01-01T00:00:00+25:00",
            "2024-01-01T00:00:00+01:99",
        ] {
            assert!(parse_iso_instant_micros(bad).is_none());
        }
        assert_eq!(format_compact_f64(-0.000_000_1), "0");
        assert_eq!(format_compact_f64(1.25), "1.25");
        assert!(parse_json_stream("\"hi\" 123 true").is_some());
        assert!(parse_json_stream("{\"a\":\"b\\\"c\"}{\"d\":[]}").is_some());
        assert!(parse_json_stream("\"unterminated").is_none());
        assert!(parse_json_stream("{\"a\":\"\\").is_none());
        assert!(parse_json_stream("}").is_none());
        assert_eq!(
            to_json_pretty(&JsonValue::Object(vec![
                (String::from("e"), JsonValue::Array(Vec::new())),
                (String::from("o"), JsonValue::Object(Vec::new())),
            ])),
            "{\n  \"e\": [],\n  \"o\": {}\n}"
        );
        let dir = TempDir::new("helpers");
        {
            assert!(atomic_write(dir.path(), "nope").is_err());
            let jpath = dir.path().join("no_nl.jsonl");
            let _ = fs::write(&jpath, "{\"a\":1}");
            assert!(append_jsonl(&jpath, &JsonValue::Object(vec![])).is_ok());
            assert!(append_jsonl(dir.path(), &JsonValue::Null).is_err());
            let _ = fs::write(&jpath, "\nnot-json\n[]\n{\"ok\":true}\n");
            assert_eq!(read_jsonl(&jpath).len(), 1);
            assert_eq!(read_jsonl(&dir.path().join("missing.jsonl")).len(), 0);
            let _ = dir.write("sub/a/one.txt", "1");
            let _ = dir.write("sub/b/two.txt", "2");
            assert_ne!(expand_glob_paths(dir.path(), "sub/**/*.txt").len(), 0);
            assert_ne!(expand_glob_paths(dir.path(), "sub/*/one.txt").len(), 0);
            assert_eq!(
                expand_glob_paths(dir.path(), "sub/../sub/a/one.txt").len(),
                1
            );
            assert_eq!(
                expand_glob_paths(dir.path(), "~/__nonexistent_ratchet_xyz__").len(),
                0
            );
            assert_ne!(expand_glob_paths(dir.path(), "~").len(), 0);
            assert!(glob_match("a*b*c", "axxxbyyyc"));
            assert!(!glob_match("a*b", "axxx"));
            assert_eq!(shell_split(r#"a\ b "c\d" 'e' "#), vec!["a b", "c\\d", "e"]);
            assert_eq!(markdown_ticked("`unclosed").len(), 0);
            assert_eq!(
                markdown_tables("| h1 | h2 |\n| --- | --- |\n| a | b |\nnot a row").len(),
                1
            );
            assert!(justfile_defines_var("export foo := \"bar\"", "foo"));
            assert!(!justfile_defines_var("exportfoo := \"bar\"", "foo"));
            assert_eq!(
                justfile_plain_var("export v := \"a\\nb\nc\" # comment\n", "v"),
                Some(String::from("anb\nc"))
            );
            assert!(justfile_plain_var("v := bare", "v").is_none());
            assert!(justfile_plain_var("v := \"unclosed", "v").is_none());
            assert!(justfile_plain_var("v := \"a\" + \"b\"", "v").is_none());
            assert!(justfile_echoed_recipe("r:\n    echo a\n    echo b\n", "r").is_none());
            assert!(justfile_echoed_recipe("@r arg:\n    @printf 'none: x'\n", "r").is_some());
            assert!(!is_valid_ident(""));
        }
    }

    #[test]
    fn ci_jobs_edge_cases_and_failure_paths() {
        let dir = TempDir::new("jobs-edge");
        {
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            assert!(shape_ci_jobs(dir.path(), true).is_err());
            let _ = dir.write(
                "justfile",
                "tier1_gates := \"a b\"\ntier1_sharded := \"a\"\ntier1_jobs := \"a a rest\"\n",
            );
            let _ = dir.write(BINDING_PATH, "## Speed\n");
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(BINDING_PATH, "## Speed\n- Shards: 2\n");
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(
                "justfile",
                "tier1_gates := \"a b\"\ntier1_sharded := \"\"\ntier1_jobs := \"a=a,b rest=b\"\n",
            );
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(
                "justfile",
                "tier1_gates := \"a b\"\ntier1_sharded := \"\"\ntier1_jobs := \"unknown\"\n",
            );
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(
                "justfile",
                "tier1_gates := bare\ntier1_sharded := \"\"\ntier1_jobs := \"rest\"\n",
            );
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(
                "justfile",
                "tier1_gates := \"a\"\ntier1_sharded := bare\ntier1_jobs := \"rest\"\n",
            );
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(
                "justfile",
                "tier1_gates := \"a\"\ntier1_sharded := \"\"\ntier1_jobs := bare\n",
            );
            assert!(shape_ci_jobs(dir.path(), false).is_err());
            let _ = dir.write(
                "justfile",
                "tier2_gates := \"m\"\ntier2_sharded := \"m\"\ntier2_jobs := \"m\"\n",
            );
            assert!(shape_ci_jobs(dir.path(), true).is_ok());
            let _ = dir.write("justfile", "tier2_gates := \"m\"\n");
            assert!(shape_ci_jobs(dir.path(), true).is_err());
            let _ = dir.write("justfile", "tier2_gates := \"m\"\ntier2_sharded := \"m\"\n");
            let _ = dir.write(BINDING_PATH, "## Speed\n");
            assert!(shape_ci_jobs(dir.path(), true).is_err());

            let _ = dir.write("justfile", "tier1_gates := \"g1 g2\"\ntier1_sharded := \"\"\ntier1_jobs := \"g1 grp=g2\"\ntier2_gates := \"d1\"\n");
            let alone_ok = run_ci_job(&CiRunJobOptions {
                root: dir.path().to_path_buf(),
                name: String::from("g1"),
                deep: false,
                runner: String::from("sh -c 'echo ok; echo e >&2' --"),
                jobs: None,
                report: None,
            });
            assert!(alone_ok.is_ok());
            let deep_ok = run_ci_job(&CiRunJobOptions {
                root: dir.path().to_path_buf(),
                name: String::from("d1"),
                deep: true,
                runner: String::from("echo"),
                jobs: None,
                report: None,
            });
            assert!(deep_ok.is_ok());
            assert!(
                run_ci_job(&CiRunJobOptions {
                    root: dir.path().to_path_buf(),
                    name: String::from("nope"),
                    deep: true,
                    runner: String::from("echo"),
                    jobs: None,
                    report: None,
                })
                .is_err()
            );
            assert!(
                run_ci_job(&CiRunJobOptions {
                    root: dir.path().to_path_buf(),
                    name: String::from("g1"),
                    deep: false,
                    runner: String::new(),
                    jobs: None,
                    report: None,
                })
                .is_err()
            );
            let fail_grp = run_ci_job(&CiRunJobOptions {
                root: dir.path().to_path_buf(),
                name: String::from("grp"),
                deep: false,
                runner: String::from("sh -c 'printf err; exit 3' --"),
                jobs: Some(1),
                report: Some(PathBuf::from("fail.jsonl")),
            });
            assert!(fail_grp.is_ok_and(|o| o.exit_code == 3));
            let bad_bin = run_ci_job(&CiRunJobOptions {
                root: dir.path().to_path_buf(),
                name: String::from("grp"),
                deep: false,
                runner: String::from("/nonexistent_runner_xyz"),
                jobs: Some(1),
                report: None,
            });
            assert!(bad_bin.is_ok_and(|o| o.exit_code == 127));
        }
    }

    #[test]
    fn budget_edge_cases_work_ceilings_loop_and_lowering() {
        let toml = "\
[ceilings]
tier0_seconds = 30
[ceilings.seconds]
a = 10
bite-all = 20
tier1 = 5
[ceilings.ci_seconds]
a = 8
[ceilings.per_gate]
pg = 12
[ceilings.loop]
seconds = 40
local_seconds = 25
[ceilings.work.g]
ops = 10
";
        assert_eq!(
            held_ceiling(toml, "loop", None, false),
            (Some(25.0), Some(String::from("loop")))
        );
        assert_eq!(
            held_ceiling(toml, "loop", None, true),
            (Some(40.0), Some(String::from("loop")))
        );
        assert_eq!(
            held_ceiling(toml, "a", Some("tier1"), true),
            (Some(5.0), Some(String::from("tier1")))
        );
        assert_eq!(
            held_ceiling(toml, "bite", Some("tier1"), false),
            (Some(20.0), Some(String::from("bite-all")))
        );
        assert_eq!(
            held_ceiling(
                "[ceilings.seconds]\nbite = 5\nbite-all = 20\n",
                "bite",
                None,
                false
            ),
            (Some(5.0), None)
        );
        assert_eq!(
            held_ceiling(
                "[ceilings.seconds]\ntier1 = 5\n",
                "bite",
                Some("tier1"),
                false
            ),
            (Some(5.0), Some(String::from("tier1")))
        );
        assert_eq!(held_ceiling("", "bite", None, false), (None, None));
        assert_eq!(scoped_seconds_ceilings(toml, false).get("pg"), Some(&12.0));
        assert_eq!(scoped_seconds_ceilings("bad = [", false).len(), 0);
        assert_eq!(read_work_ceilings("bad = [", "g").len(), 0);
        assert_eq!(
            parse_work_lines("ratchet-work: a\nratchet-work: 1bad 5\nratchet-work: ok 3\n")
                .get("ok"),
            Some(&3.0)
        );
        let updated = with_toml_table_entry(
            "[ceilings.seconds]\na = 10\n\n[other]\nx = 1\n",
            "ceilings.seconds",
            "a",
            5.0,
        );
        assert!(updated.contains("a = 5"));
        let inserted = with_toml_table_entry(
            "[ceilings.seconds]\na = 10\n\n[other]\nx = 1\n",
            "ceilings.seconds",
            "b",
            6.0,
        );
        assert!(inserted.contains("b = 6"));

        let near = BudgetOutcome {
            key: String::from("k"),
            seconds: 8.0,
            ceiling: Some(10.0),
            exit_code: 0,
            tier: None,
            blocks: true,
        };
        assert!(
            format_outcome_lines(&near)
                .iter()
                .any(|l| l.contains("80%"))
        );
        let zero_c = BudgetOutcome {
            key: String::from("k"),
            seconds: 0.0,
            ceiling: Some(0.0),
            exit_code: 0,
            tier: None,
            blocks: true,
        };
        assert!(zero_c.share().is_none());
        let failed = BudgetOutcome {
            key: String::from("k"),
            seconds: 1.0,
            ceiling: Some(10.0),
            exit_code: 2,
            tier: None,
            blocks: true,
        };
        assert_eq!(failed.status(), "failed");
        assert_eq!(failed.verdict(), 2);
        let missing_w = WorkOutcome {
            gate: String::from("g"),
            count: String::from("c"),
            measured: None,
            ceiling: 5.0,
        };
        assert!(missing_w.format_line().contains("missing"));
        assert_eq!(missing_w.verdict(), 1);

        let dir = TempDir::new("budget-edge");
        {
            let _ = dir.write(
                THRESHOLDS_PATH,
                "[ceilings.seconds]\ng = 100\n[ceilings.work.g]\nc = 10\n",
            );
            let rep = PathBuf::from("t.jsonl");
            for i in 0..12 {
                let _ = append_jsonl(
                    &dir.path().join(&rep),
                    &JsonValue::Object(vec![
                        (String::from("key"), JsonValue::Str(String::from("g"))),
                        (String::from("seconds"), json_f64(1.0 + f64::from(i % 2))),
                        (
                            String::from("status"),
                            JsonValue::Str(String::from("green")),
                        ),
                        (String::from("exit"), JsonValue::I64(0)),
                        (
                            String::from("work"),
                            JsonValue::Object(vec![(String::from("c"), json_f64(2.0))]),
                        ),
                    ]),
                );
            }
            let mut out = Vec::new();
            let offer = run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("g"),
                    file: PathBuf::from(THRESHOLDS_PATH),
                    report: Some(rep.clone()),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: None,
                    command: Some(vec![
                        String::from("sh"),
                        String::from("-c"),
                        String::from("echo 'ratchet-work: c 2'"),
                    ]),
                },
                &mut out,
            );
            assert!(offer.is_ok_and(|r| r.lines.iter().any(|l| l.contains("can be lowered"))));
            let set_work = run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("g"),
                    file: PathBuf::from(THRESHOLDS_PATH),
                    report: Some(rep.clone()),
                    tier: None,
                    over: OverPolicy::Block,
                    work: vec![String::from("c"), String::from("missing_cnt")],
                    set_headroom: Some(WORK_HEADROOM),
                    command: None,
                },
                &mut out,
            );
            assert!(set_work.is_ok());
            assert!(
                run_budget(
                    &BudgetOptions {
                        root: dir.path().to_path_buf(),
                        key: String::from("g"),
                        file: PathBuf::from(THRESHOLDS_PATH),
                        report: None,
                        tier: None,
                        over: OverPolicy::Block,
                        work: Vec::new(),
                        set_headroom: None,
                        command: None,
                    },
                    &mut out,
                )
                .is_err()
            );
            let empty_cmd = run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("g"),
                    file: PathBuf::from(THRESHOLDS_PATH),
                    report: None,
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: None,
                    command: Some(Vec::new()),
                },
                &mut out,
            );
            assert!(empty_cmd.is_ok_and(|r| r.exit_code == 2));
            let fail_work = run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("g"),
                    file: PathBuf::from(THRESHOLDS_PATH),
                    report: None,
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: None,
                    command: Some(vec![String::from("true")]),
                },
                &mut out,
            );
            assert!(fail_work.is_ok_and(|r| r.exit_code == 1));
        }
    }

    #[test]
    fn forge_runs_doubts_yaml_loop_and_proven_failure_cases() {
        let sha = "a".repeat(40);
        let pull = PullSpec {
            number: 1,
            sha: sha.clone(),
            branch: String::from("b"),
            base: String::from("main"),
            repository: String::from("o/r"),
        };
        assert_eq!(
            evaluate_forge_ci(&pull, "bad", Some("[]"), Some("[]"))[0].code,
            "unreadable"
        );
        assert_eq!(
            evaluate_forge_ci(
                &pull,
                r#"{"total_count":2,"workflow_runs":[]}"#,
                Some("[]"),
                Some("[]")
            )[0]
            .code,
            "unreadable"
        );
        let stacked_pulls = format!(
            r#"[{{"number":1,"state":"open","head":{{"ref":"b","sha":"{sha}","repo":{{"full_name":"o/r"}}}},"base":{{"ref":"dev"}}}},{{"number":2,"state":"open","head":{{"ref":"b","sha":"{sha}","repo":{{"full_name":"o/r"}}}},"base":{{"ref":"main"}}}}]"#
        );
        let d_stacked = evaluate_forge_ci(
            &pull,
            r#"{"total_count":1,"workflow_runs":[{"status":"completed"}]}"#,
            Some(&stacked_pulls),
            Some("[]"),
        );
        assert!(d_stacked.iter().any(|d| d.code == "target"));
        assert!(d_stacked.iter().any(|d| d.code == "unnamed" && d.owner));
        let stacked_only = format!(
            r#"[{{"number":1,"state":"open","head":{{"ref":"b","sha":"{sha}","repo":{{"full_name":"o/r"}}}},"base":{{"ref":"dev"}}}}]"#
        );
        assert!(
            evaluate_forge_ci(
                &pull,
                r#"{"total_count":0,"workflow_runs":[]}"#,
                Some(&stacked_only),
                Some("[]")
            )
            .iter()
            .any(|d| d.code == "target")
        );
        let twin_pulls = format!(
            r#"[{{"number":1,"state":"open","head":{{"ref":"b","sha":"{sha}","repo":{{"full_name":"o/r"}}}},"base":{{"ref":"main"}}}},{{"number":9,"state":"closed","head":{{"ref":"b","sha":"{sha}","repo":{{"full_name":"o/r"}}}},"base":{{"ref":"other"}}}}]"#
        );
        let failing_ci = format!(
            r#"{{"total_count":2,"workflow_runs":[{{"id":1,"event":"pull_request","path":".github/workflows/ci.yml","status":"completed","conclusion":"success","head_sha":"{sha}","head_branch":"b","created_at":"2026-04-15T10:00:00Z","head_repository":{{"full_name":"o/r"}},"pull_requests":[{{"number":1,"base":{{"ref":"main"}}}}]}},{{"id":2,"event":"pull_request","path":".github/workflows/ci.yml","status":"completed","conclusion":"failure","head_sha":"{sha}","head_branch":"b","created_at":"2026-04-15T11:00:00Z","head_repository":{{"full_name":"o/r"}},"pull_requests":[{{"number":1,"base":{{"ref":"main"}}}}]}}]}}"#
        );
        let d_twin = evaluate_forge_ci(&pull, &failing_ci, Some(&twin_pulls), Some("[]"));
        assert!(d_twin.iter().any(|d| d.code == "twin"));
        assert!(d_twin.iter().any(|d| d.code == "ci"));
        assert!(
            evaluate_forge_ci(
                &pull,
                r#"{"total_count":0,"workflow_runs":[]}"#,
                Some("[]"),
                Some("[]")
            )
            .iter()
            .any(|d| d.code == "moved")
        );

        let wf_yaml = "\
jobs:
  a:
    runs-on: ubuntu-latest # comment
  b:
    needs: ['a',
      'a']
  c:
    needs:
      - \"a\"
      - b
  loop:
    needs: c
top: true
";
        let dag = parse_workflow_needs(wf_yaml);
        assert_eq!(dag.get("b").map(Vec::len), Some(2));
        assert_eq!(dag.get("c").map(Vec::len), Some(2));
        assert!(!dag.contains_key("loop"));
        let mut cyc = BTreeMap::new();
        cyc.insert(String::from("a"), vec![String::from("b")]);
        cyc.insert(String::from("b"), vec![String::from("a")]);
        assert!(topological_sort(&cyc).is_none());

        let dir = TempDir::new("forge-loop-edge");
        {
            let _ = init_git_repo(&dir);
            let tip_sha = git_ok(dir.path(), &["rev-parse", "HEAD"]);
            let runs_mix = format!(
                r#"{{"total_count":3,"workflow_runs":[{{"id":1,"event":"push","status":"completed","conclusion":"cancelled","head_sha":"{tip_sha}","created_at":"2026-04-15T10:00:00Z","head_repository":{{"full_name":"o/r"}}}},{{"id":2,"event":"push","status":"in_progress","conclusion":null,"head_sha":"{tip_sha}","created_at":"2026-04-15T11:00:00Z","head_repository":{{"full_name":"o/r"}}}},{{"id":3,"event":"push","status":"completed","conclusion":"failure","head_sha":"{tip_sha}","created_at":"2026-04-15T09:00:00Z","head_repository":{{"full_name":"o/r"}}}}]}}"#
            );
            assert_eq!(
                evaluate_on_tip(&runs_mix, dir.path(), "HEAD", "o/r", false),
                "red"
            );
            assert_eq!(
                evaluate_on_tip(
                    r#"{"total_count":2,"workflow_runs":[]}"#,
                    dir.path(),
                    "HEAD",
                    "o/r",
                    false
                ),
                "red"
            );
            let (line, ans) = build_deep_answer(&runs_mix, dir.path(), "HEAD", "o/r", &[]);
            assert!(!asks_deep_start(&line, &ans));
            assert!(
                format_speaks(
                    &line,
                    &DeepAnswer {
                        runs: None,
                        start: String::new()
                    },
                    &tip_sha,
                    DeepState::Green
                )
                .contains("not known")
            );

            let wf = dir.path().join("w.yml");
            let _ = fs::write(&wf, "jobs:\n  a:\n    needs: b\n  b:\n    needs: a\n");
            let cyc_res = evaluate_forge_loop(
                &ForgeLoopOptions {
                    root: dir.path().to_path_buf(),
                    workflow: wf.clone(),
                    jobs_status: 0,
                    artifacts: None,
                    place: String::from("default-branch"),
                    report: None,
                },
                Some("{}"),
            );
            assert_eq!(cyc_res.exit_code, 0);
            let _ = dir.write(THRESHOLDS_PATH, "[ceilings.loop]\nci_seconds = 5\n");
            let _ = fs::write(&wf, "jobs:\n  a:\n    runs-on: ubuntu-latest\n");
            let art_dir = dir.path().join("art/timing-a");
            let _ = fs::create_dir_all(&art_dir);
            let _ = fs::write(
                art_dir.join("timing.jsonl"),
                "{\"key\":\"lint\",\"seconds\":1.0,\"status\":\"green\"}\n{\"key\":\"lint\",\"seconds\":2.0,\"status\":\"red\"}\n{\"kind\":\"tier\"}\n",
            );
            for bad_jobs in [
                "",
                "bad",
                "{}",
                r#"{"jobs":[]}"#,
                r#"{"total_count":2,"jobs":[{"name":"a","status":"completed","started_at":"2026-04-15T10:00:00Z","completed_at":"2026-04-15T10:00:01Z"}]}"#,
                r#"{"jobs":[{"name":"a","status":"completed"}]}"#,
                r#"{"jobs":[{"name":"a","status":"completed","started_at":"2026-04-15T10:00:10Z","completed_at":"2026-04-15T10:00:05Z"}]}"#,
            ] {
                let r = evaluate_forge_loop(
                    &ForgeLoopOptions {
                        root: dir.path().to_path_buf(),
                        workflow: wf.clone(),
                        jobs_status: 0,
                        artifacts: Some(dir.path().join("art")),
                        place: String::from("default-branch"),
                        report: Some(PathBuf::from("l.jsonl")),
                    },
                    Some(bad_jobs),
                );
                assert!(r.lines.iter().any(|l| l.contains("not judged")));
            }
            let gh_err = evaluate_forge_loop(
                &ForgeLoopOptions {
                    root: dir.path().to_path_buf(),
                    workflow: wf.clone(),
                    jobs_status: 1,
                    artifacts: None,
                    place: String::from("default-branch"),
                    report: None,
                },
                Some("{}"),
            );
            assert!(gh_err.lines.iter().any(|l| l.contains("gh exited 1")));
            let slow_default = evaluate_forge_loop(
                &ForgeLoopOptions {
                    root: dir.path().to_path_buf(),
                    workflow: wf,
                    jobs_status: 0,
                    artifacts: Some(dir.path().join("art")),
                    place: String::from("default-branch"),
                    report: Some(PathBuf::from("l2.jsonl")),
                },
                Some(
                    r#"{"total_count":2,"jobs":[{"name":"loop","status":"completed"},{"name":"a","status":"completed","conclusion":"success","created_at":"2026-04-15T10:00:00Z","started_at":"2026-04-15T10:00:20Z","completed_at":"2026-04-15T10:00:40Z"}]}"#,
                ),
            );
            assert_eq!(slow_default.exit_code, 0);
            assert!(slow_default.lines.iter().any(|l| l.contains("runner wait")));
            assert!(
                slow_default
                    .lines
                    .iter()
                    .any(|l| l.contains("::warning title=ratchet-loop::"))
            );
        }
    }

    #[test]
    fn already_proven_cache_report_red_changed_and_service_edge_cases() {
        let dir = TempDir::new("all-edges");
        {
            assert!(read_merge_head(dir.path(), None).is_err());
            let _ = init_git_repo(&dir);
            let base = git_ok(dir.path(), &["rev-parse", "HEAD"]);
            let _ = dir.write("f2.txt", "2\n");
            let _ = git_ok(dir.path(), &["add", "."]);
            let _ = git_ok(dir.path(), &["commit", "-m", "c2"]);
            let head_sha = git_ok(dir.path(), &["rev-parse", "HEAD"]);
            assert!(read_merge_head(dir.path(), Some("badsha")).is_err());
            assert!(read_merge_head(dir.path(), None).is_err());
            assert!(read_merge_head(dir.path(), Some(&head_sha)).is_ok());

            let run_f = dir.path().join("run.json");
            let prov_f = dir.path().join("prov.json");
            let tdir = dir.path().join("timings");
            let _ = fs::create_dir_all(&tdir);
            let valid_run = format!(
                r#"{{"id":10,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{head_sha}","created_at":"2026-04-15T10:00:00Z","run_started_at":"2026-04-15T09:59:00Z","pull_requests":[]}}"#
            );
            let _ = fs::write(&run_f, &valid_run);
            record_already_proven(dir.path(), &prov_f, Some(&head_sha));
            let _ = fs::write(
                tdir.join("a.jsonl"),
                "{\"key\":\"tier0\",\"seconds\":1.0,\"status\":\"green\",\"exit\":0,\"run\":\"10\"}\n{\"kind\":\"group\",\"job\":\"g\",\"run\":\"10\"}\n{\"kind\":\"tier\",\"gates\":[\"lint\"],\"run\":\"10\"}\n",
            );
            let _ = dir.write(THRESHOLDS_PATH, "[ceilings.seconds]\ntier0 = 10\n");
            let _ = dir.write("justfile", "tier0_gates := \"lint\"\ntier1_gates := \"test\"\ntier1_sharded := \"\"\ntier1_jobs := \"test\"\n");
            let _ = dir.write(BINDING_PATH, "## Speed\n- Shards: 1\n- Cache: `cache_x`\n");
            let miss_job = judge_already_proven(&AlreadyProvenJudgeOptions {
                root: dir.path().to_path_buf(),
                repository: String::from("o/r"),
                attempt: String::from("1"),
                run_path: run_f.clone(),
                proven_path: prov_f.clone(),
                timings_dir: tdir.clone(),
                head: Some(head_sha.clone()),
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                output: None,
            });
            assert!(miss_job.contains("missing passing timing record for test"));
            for bad_rec in [
                "",
                "\n",
                "corrupt",
                "[]",
                r#"{"key":"tier0","seconds":1,"status":"green","exit":0,"run":"999"}"#,
                r#"{"key":"tier0","seconds":1,"status":"green","exit":0,"over":true,"run":"10"}"#,
                r#"{"key":"tier0","seconds":1,"status":"red","exit":0,"run":"10"}"#,
                r#"{"key":"tier0","seconds":1,"status":"green","exit":1,"run":"10"}"#,
                r#"{"seconds":1,"status":"green","exit":0,"run":"10"}"#,
                r#"{"key":"tier0","seconds":-1,"status":"green","exit":0,"run":"10"}"#,
                r#"{"key":"tier0","seconds":1,"status":"green","run":"10"}"#,
                r#"{"key":"tier0","seconds":99,"status":"green","exit":0,"run":"10"}"#,
            ] {
                let _ = fs::write(tdir.join("a.jsonl"), bad_rec);
                let out = judge_already_proven(&AlreadyProvenJudgeOptions {
                    root: dir.path().to_path_buf(),
                    repository: String::from("o/r"),
                    attempt: String::from("1"),
                    run_path: run_f.clone(),
                    proven_path: prov_f.clone(),
                    timings_dir: tdir.clone(),
                    head: Some(head_sha.clone()),
                    max_age: 3600.0,
                    now: Some(String::from("2026-04-15T10:10:00Z")),
                    output: None,
                });
                assert!(out.starts_with("already_proven: run:"));
            }
            let _ = fs::write(
                &prov_f,
                format!(
                    r#"{{"schema":1,"base":"{base}","head":"{head_sha}","tree":"{}","lane":"pages"}}"#,
                    run_git(dir.path(), &["rev-parse", "HEAD^{tree}"]).unwrap_or_default()
                ),
            );
            assert!(
                judge_already_proven(&AlreadyProvenJudgeOptions {
                    root: dir.path().to_path_buf(),
                    repository: String::from("o/r"),
                    attempt: String::from("1"),
                    run_path: run_f.clone(),
                    proven_path: prov_f.clone(),
                    timings_dir: tdir.clone(),
                    head: Some(head_sha.clone()),
                    max_age: 3600.0,
                    now: Some(String::from("2026-04-15T10:10:00Z")),
                    output: None
                })
                .contains("pages lane")
            );

            let c_from_binding = run_cache_restore(&CacheRestoreOptions {
                root: dir.path().to_path_buf(),
                report: Some(PathBuf::from("c.jsonl")),
                hit: Some(String::from("false")),
                paths: Vec::new(),
            });
            assert!(c_from_binding.line.contains("nothing restored"));
            let _ = dir.write(BINDING_PATH, "## Speed\n- Cache: none: no cache\n");
            let c_none = run_cache_restore(&CacheRestoreOptions {
                root: dir.path().to_path_buf(),
                report: None,
                hit: None,
                paths: Vec::new(),
            });
            assert!(c_none.line.contains("no cache paths configured"));

            assert!(parse_shared_reports(None).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\nno table\n")).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `<name>` | `just p` | `a` | `just r1`, `just r2` | `just r1` |\n")).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `none: short` | - | - | - | - |\n")).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `none: long enough reason` | - | - | - | - |\n")).is_ok());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `bad` | `notjust` | `a` | `just r1`, `just r2` | `just r1` |\n")).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `r` | `just p` | `a` | `just r1`, `just r2` | `just r3` |\n")).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `r` | `just p` | `a` | `just r1` | `just r1` |\n")).is_err());
            assert!(parse_shared_reports(Some("## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `r` | `just p` | `a` | `just r1`, `just r2` | `just r1` |\n| `r` | `just p` | `a` | `just r1`, `just r2` | `just r1` |\n")).is_err());

            let _ = dir.write("r.out", "x\n");
            let rep_reuse1 = run_shared_report_with(
                &ReportOptions {
                    root: dir.path().to_path_buf(),
                    name: String::from("r"),
                    reader: None,
                    produce: Some(String::from("sh -c 'printf \"x\\n\" > r.out'")),
                    path: Some(String::from("r.out")),
                    reuse_tree: true,
                },
                Duration::from_secs(30),
                "",
                false,
                None,
            );
            assert_eq!(rep_reuse1.exit_code, 0);
            let rep_reuse2 = run_shared_report_with(
                &ReportOptions {
                    root: dir.path().to_path_buf(),
                    name: String::from("r"),
                    reader: None,
                    produce: Some(String::from("false")),
                    path: Some(String::from("r.out")),
                    reuse_tree: true,
                },
                Duration::from_secs(30),
                "",
                false,
                None,
            );
            assert_eq!(rep_reuse2.exit_code, 0);
            let rep_missing = run_shared_report(&ReportOptions {
                root: dir.path().to_path_buf(),
                name: String::from("m"),
                reader: None,
                produce: Some(String::from("true")),
                path: Some(String::from("never.out")),
                reuse_tree: false,
            });
            assert_eq!(rep_missing.exit_code, 1);

            let long_log = format!(
                "==> big <==\n{}\nparallel: big: red (exit 1) in 1.0s\n",
                "x".repeat(7000)
            );
            assert!(format_red_gates(&long_log, 2).is_some_and(|s| s.contains(RED_GATES_CLIPPED)));
            assert!(
                format_red_gates(
                    "parallel: : green in 1.0s\nparallel: a: red (exit x) in 1.0s\n",
                    5
                )
                .is_none()
            );

            assert_eq!(
                run_changed(&ChangedOptions {
                    root: dir.path().to_path_buf(),
                    command: Vec::new()
                })
                .exit_code,
                2
            );
            assert_eq!(
                run_changed(&ChangedOptions {
                    root: dir.path().to_path_buf(),
                    command: vec![String::from("/nonexistent_cmd_xyz")]
                })
                .exit_code,
                127
            );

            assert!(bind_ephemeral_port("999.999.999.999:0").is_err());
            assert!(parse_service_url("http://[::1]:8080/x").is_ok());
            assert!(parse_service_url("https://[::1]/x").is_ok());
            assert!(parse_service_url("http://:80/").is_err());
            assert!(parse_service_url("http://[::1").is_err());
            assert!(parse_service_url("http://localhost:bad/").is_err());
            assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|listener| {
                let port = listener.local_addr().map_or(0, |a| a.port());
                assert!(
                    probe_ready_url(&format!("tcp://127.0.0.1:{port}"), Duration::from_secs(1))
                        .is_ok()
                );
                let already = run_with_service(&WithServiceOptions {
                    root: dir.path().to_path_buf(),
                    boot: String::from("true"),
                    ready: format!("http://127.0.0.1:{port}/"),
                    timeout_secs: 1.0,
                    env_pairs: Vec::new(),
                    refuses: Vec::new(),
                    graceful_secs: None,
                    signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
                    loopback_only: false,
                    listens: Vec::new(),
                    command: Vec::new(),
                });
                assert!(
                    already
                        .problems
                        .iter()
                        .any(|p| p.contains("already answers"))
                );
                true
            }));
            let log_many = dir.path().join("many.log");
            let mut many = String::new();
            for n in 0..80 {
                let _ = writeln!(many, "line {n}");
            }
            let _ = fs::write(&log_many, many);
            assert!(
                format_boot_tail(&log_many, true)
                    .iter()
                    .any(|l| l.contains("lines left out"))
            );
            assert!(
                format_boot_tail(&log_many, false)
                    .iter()
                    .any(|l| l.contains("boot output (tail)"))
            );
            assert!(
                spawn_boot_service(
                    "trap '' TERM; sleep 10",
                    dir.path(),
                    &BTreeMap::new(),
                    &dir.path().join("sigkill.log"),
                )
                .is_ok_and(|mut guard| {
                    guard.stop_group_with_grace(Duration::ZERO);
                    true
                })
            );
            assert!(
                spawn_boot_service(
                    "trap '' TERM; sleep 10",
                    dir.path(),
                    &BTreeMap::new(),
                    &dir.path().join("sigkill-loop.log"),
                )
                .is_ok_and(|mut guard| {
                    thread::sleep(Duration::from_millis(50));
                    guard.stop_group_with_grace(Duration::from_millis(40));
                    true
                })
            );
        }
    }

    #[test]
    fn coverage_helpers_and_ci_jobs() {
        assert!(parse_json_stream("{\"a\":\"x\\\"y\"}   ").is_some_and(|v| v.len() == 1));
        let pretty_arr = to_json_pretty(&JsonValue::Array(vec![
            JsonValue::I64(1),
            JsonValue::I64(2),
        ]));
        assert!(pretty_arr.contains(",\n"));
        assert!(ensure_parent_dir(Path::new("")).is_ok());

        let dir = TempDir::new("cov-helpers");
        let empty_jsonl = dir.write("empty.jsonl", "");
        assert!(append_jsonl(&empty_jsonl, &JsonValue::Object(vec![])).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ro_dir = dir.path().join("ro");
            assert!(fs::create_dir_all(&ro_dir).is_ok());
            assert!(fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).is_ok());
            assert!(atomic_write(&ro_dir.join("f.txt"), "hi").is_err());
            let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));
        }

        let repo = TempDir::new("cov-base");
        git_ok(repo.path(), &["init", "-b", "topic"]);
        repo.write("f.txt", "1\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "c1"]);
        repo.write("f.txt", "2\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "c2"]);
        assert!(base_commit(repo.path(), Some("HEAD")).is_some());
        assert!(base_commit(repo.path(), None).is_some());
        repo.write(
            CONFIG_FILENAME,
            "[project]\nname = \"demo\"\nschema_version = 1\ndefault_branch = \"trunk\"\n",
        );
        git_ok(
            repo.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        let cands = default_branch_candidates(repo.path());
        assert!(cands.iter().any(|c| c == "origin/trunk"));
        assert!(cands.iter().any(|c| c == "trunk"));

        assert!(!glob_match("ab", "ac"));
        assert!(glob_match("a**", "a"));
        dir.write("sub/a/one.txt", "1");
        assert_ne!(
            expand_glob_paths(dir.path(), "./sub/../sub/a/*.txt").len(),
            0
        );
        assert_eq!(expand_glob_paths(dir.path(), "nope/*.txt").len(), 0);
        let mut dirs_out = Vec::new();
        collect_dirs_recursive(&dir.path().join("no_such_dir"), &mut dirs_out);
        assert_eq!(dirs_out.len(), 1);

        assert_eq!(
            justfile_plain_var("plain := \"ok\"\n", "plain"),
            Some(String::from("ok"))
        );
        assert!(
            justfile_echoed_recipe(
                "foo := \"1\"\nbar:\n    echo a\nnext:\n    echo b\n",
                "miss"
            )
            .is_none()
        );
        assert_eq!(
            waiting_gates("| Gate | Notes |\n| --- | --- |\n| `a` | `x` |\n", "").len(),
            0
        );

        let toml_only = TempDir::new("cov-toml-only");
        toml_only.write("justfile", "# empty\n");
        toml_only.write(
            CONFIG_FILENAME,
            "\
[project]
name = \"demo\"
schema_version = 1

[[gate]]
name = \"g1\"
question = \"Q1\"
tier = \"1\"
command = \"echo ok\"

[[gate]]
name = \"g2\"
question = \"Q2\"
tier = \"2\"
command = \"echo ok\"
",
        );
        assert!(shape_ci_jobs(toml_only.path(), false).is_ok());
        assert!(shape_ci_jobs(toml_only.path(), true).is_ok());

        let no_lists = TempDir::new("cov-no-lists");
        no_lists.write("justfile", "# no vars\n");
        assert!(shape_ci_jobs(no_lists.path(), false).is_err());
        assert!(shape_ci_jobs(no_lists.path(), true).is_err());
        assert!(select_ci_job(no_lists.path(), "missing", false).is_err());

        let t2_idle = TempDir::new("cov-t2-idle");
        t2_idle.write(
            BINDING_PATH,
            "## Gates\n| Gate | Tool |\n| --- | --- |\n| `slow` | `later: wait` |\n## Speed\n- Shards: 2\n",
        );
        t2_idle.write(
            "justfile",
            "tier2_gates := \"slow\"\ntier2_sharded := \"\"\nslow:\n    @echo 'later: wait'\n",
        );
        assert!(shape_ci_jobs(t2_idle.path(), true).is_ok_and(|s| s.notices.len() == 1));

        let with_jobs = TempDir::new("cov-jobs-miss");
        with_jobs.write(
            "justfile",
            "tier1_gates := \"a\"\ntier1_sharded := \"\"\ntier1_jobs := \"a\"\n",
        );
        assert!(select_ci_job(with_jobs.path(), "nope", false).is_err());

        let cfg_only = TempDir::new("cov-cfg-only");
        cfg_only.write(
            CONFIG_FILENAME,
            "[project]\nname = \"d\"\nschema_version = 1\n[[gate]]\nname = \"g1\"\nquestion = \"Q\"\ntier = \"1\"\ncommand = \"echo ok\"\n",
        );
        assert!(select_ci_job(cfg_only.path(), "g1", false).is_ok());
        assert!(select_ci_job(cfg_only.path(), "nope", false).is_err());
    }

    #[test]
    fn coverage_budget_and_forge_tip_deep() {
        let unbounded = BudgetOutcome {
            key: String::from("k"),
            seconds: 1.0,
            ceiling: None,
            tier: None,
            exit_code: 0,
            blocks: true,
        };
        assert_eq!(unbounded.status(), "unbounded");
        assert!(unbounded.format_line().contains("no ceiling recorded"));

        assert_eq!(held_ceiling("", LOOP_JOB, None, false), (None, None));
        assert_eq!(
            parse_work_lines("normal line\nratchet-work: items 2\n").len(),
            1
        );
        let up1 = with_toml_table_entry("a = 1", "ceilings.seconds", "k", 2.0);
        assert!(up1.contains("a = 1\n\n[ceilings.seconds]\nk = 2\n"));
        let up2 = with_toml_table_entry("a = 1\n", "ceilings.seconds", "k", 2.0);
        assert!(up2.contains("a = 1\n\n[ceilings.seconds]\nk = 2\n"));

        let mixed_recs = vec![
            JsonValue::Object(vec![(
                String::from("kind"),
                JsonValue::Str(String::from("x")),
            )]),
            JsonValue::Object(vec![(
                String::from("key"),
                JsonValue::Str(String::from("other")),
            )]),
            JsonValue::Object(vec![
                (String::from("key"), JsonValue::Str(String::from("k"))),
                (String::from("status"), JsonValue::Str(String::from("red"))),
            ]),
            JsonValue::Object(vec![
                (String::from("key"), JsonValue::Str(String::from("k"))),
                (
                    String::from("status"),
                    JsonValue::Str(String::from("green")),
                ),
                (String::from("exit"), JsonValue::I64(1)),
            ]),
            JsonValue::Object(vec![
                (String::from("key"), JsonValue::Str(String::from("k"))),
                (
                    String::from("status"),
                    JsonValue::Str(String::from("green")),
                ),
                (String::from("exit"), JsonValue::I64(0)),
                (String::from("seconds"), json_f64(2.0)),
            ]),
        ];
        assert_eq!(qualifying_seconds(&mixed_recs, "k").len(), 1);
        assert_eq!(qualifying_work(&mixed_recs, "k", "w", None).len(), 0);
        assert!(lowered_ceiling(Some(1.0), 2.0, 1.25).is_none());
        assert!(lowering_offer("k", 2.0, &mixed_recs, 1.25).is_none());

        let dir = TempDir::new("cov-budget");
        dir.write(CONFIG_FILENAME, "[ceilings.seconds]\nk = 9\n");
        let (_, fallback_txt) = load_thresholds_text(dir.path(), Path::new(THRESHOLDS_PATH));
        assert!(fallback_txt.contains("k = 9"));

        let rep = dir.path().join("t.jsonl");
        let mut five_recs = Vec::new();
        for i in 0..5 {
            let rec = JsonValue::Object(vec![
                (String::from("key"), JsonValue::Str(String::from(LOOP_JOB))),
                (String::from("seconds"), json_f64(2.0)),
                (
                    String::from("status"),
                    JsonValue::Str(String::from("green")),
                ),
                (String::from("exit"), JsonValue::I64(0)),
                (
                    String::from("work"),
                    JsonValue::Object(vec![(String::from("w"), json_f64(10.0 + f64::from(i)))]),
                ),
            ]);
            assert!(append_jsonl(&rep, &rec).is_ok());
            five_recs.push(rec);
        }
        assert!(lowering_offer(LOOP_JOB, 3.0, &five_recs, 1.25).is_none());
        let thr = dir.path().join("thr.toml");
        assert!(
            apply_set_ceiling(
                &thr,
                String::from("[ceilings.loop]\nlocal_seconds = 100\nci_seconds = 100\n"),
                LOOP_JOB,
                &[],
                1.25,
                &rep
            )
            .is_ok_and(|(_, lines)| lines.iter().any(|l| l.contains("ceilings.loop")))
        );
        assert!(
            apply_set_ceiling(
                &thr,
                String::from("[ceilings.loop]\nlocal_seconds = 1\nci_seconds = 1\n"),
                LOOP_JOB,
                &[],
                1.25,
                &rep
            )
            .is_ok_and(|(_, lines)| lines.is_empty())
        );
        assert!(
            apply_set_ceiling(
                &thr,
                String::from("[ceilings.work.loop]\nw = 15\n"),
                LOOP_JOB,
                &[String::from("w")],
                1.25,
                &rep,
            )
            .is_ok_and(|(_, lines)| lines.is_empty())
        );

        let mut sink = Vec::new();
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from(LOOP_JOB),
                    file: PathBuf::from("thr_run.toml"),
                    report: Some(PathBuf::from("t.jsonl")),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(1.25),
                    command: Some(vec![String::from("true")]),
                },
                &mut sink,
            )
            .is_ok()
        );
        let bad_thr_dir = dir.path().join("dir_as_thr");
        assert!(fs::create_dir_all(&bad_thr_dir).is_ok());
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from(LOOP_JOB),
                    file: PathBuf::from("dir_as_thr"),
                    report: Some(PathBuf::from("t.jsonl")),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(1.25),
                    command: None,
                },
                &mut sink,
            )
            .is_err()
        );
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from(LOOP_JOB),
                    file: PathBuf::from("dir_as_thr"),
                    report: Some(PathBuf::from("t.jsonl")),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(1.25),
                    command: Some(vec![String::from("true")]),
                },
                &mut sink,
            )
            .is_err()
        );

        assert!(parse_rows(Some("{}")).is_none());
        assert!(parse_newest_page("{}{}").is_none());
        assert!(parse_newest_page(r#"{"total_count":0,"workflow_runs":[{"id":1}]}"#).is_none());

        let repo = TempDir::new("cov-forge-merge");
        let sha1 = init_git_repo(&repo);
        git_ok(repo.path(), &["checkout", "-b", "side"]);
        repo.write("side.txt", "s1\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "side commit"]);
        let side_sha = git_ok(repo.path(), &["rev-parse", "HEAD"]);
        git_ok(repo.path(), &["checkout", "main"]);
        repo.write("main.txt", "m1\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "main commit"]);
        git_ok(
            repo.path(),
            &["merge", "--no-ff", "side", "-m", "merge side"],
        );
        let merge_sha = git_ok(repo.path(), &["rev-parse", "HEAD"]);

        assert!(commit_distance(repo.path(), "not-hex", &merge_sha).is_none());
        assert!(commit_distance(repo.path(), &merge_sha, &sha1).is_none());

        let tip_payload = format!(
            r#"{{"total_count":5,"workflow_runs":[
                {{"head_repository":{{"full_name":"other/repo"}},"status":"completed","event":"push","head_sha":"{merge_sha}"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","head_sha":"{merge_sha}"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"pull_request","head_sha":"{merge_sha}"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"schedule"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"schedule","conclusion":"success","head_sha":"{merge_sha}","created_at":"2026-04-15T10:00:00Z"}}
            ]}}"#
        );
        assert_eq!(
            evaluate_on_tip(&tip_payload, repo.path(), &merge_sha, "o/r", true),
            "green"
        );
        assert_eq!(DeepState::Running.as_str(), "running");

        let line =
            git_first_parent_chain(repo.path(), &merge_sha, &[side_sha.clone(), sha1.clone()]);
        assert!(line.iter().any(|l| l.merged.contains(&side_sha)));
        let deep_payload = format!(
            r#"{{"total_count":7,"workflow_runs":[
                {{"head_repository":{{"full_name":"other/repo"}},"status":"completed","event":"push","head_sha":"{merge_sha}","created_at":"2026-04-15T10:00:00Z"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","head_sha":"{merge_sha}","created_at":"2026-04-15T10:00:00Z"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"pull_request","head_sha":"{merge_sha}","created_at":"2026-04-15T10:00:00Z"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"push","created_at":"2026-04-15T10:00:00Z"}},
                {{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"push","head_sha":"zzzz","created_at":"2026-04-15T10:00:00Z"}},
                {{"name":"d1","head_repository":{{"full_name":"o/r"}},"status":"completed","conclusion":"failure","event":"push","head_sha":"{side_sha}","created_at":"2026-04-15T10:00:00Z"}},
                {{"name":"d2","head_repository":{{"full_name":"o/r"}},"status":"completed","conclusion":"success","event":"schedule","head_sha":"{sha1}","created_at":"2026-04-15T09:00:00Z"}}
            ]}}"#
        );
        let items = parse_newest_page(&deep_payload).map_or_else(Vec::new, |(r, _)| r);
        let parsed_runs = parse_deep_runs(&items, "o/r").unwrap_or_default();
        assert_eq!(parsed_runs.len(), 2);
        let (nearest, _, _) = deep_reading(&line, &parsed_runs);
        assert!(nearest <= line.len());
        let no_runs_ans = DeepAnswer {
            runs: None,
            start: String::new(),
        };
        assert!(!asks_deep_start(&line, &no_runs_ans));
        assert!(format_deep_answer_json(&no_runs_ans).contains("null"));
        let some_ans = DeepAnswer {
            runs: Some(parsed_runs),
            start: String::from("hold"),
        };
        assert!(format_speaks(&line, &some_ans, &side_sha, DeepState::Red).contains("speaks for"));
        assert!(
            format_speaks(
                &line,
                &some_ans,
                "0000000000000000000000000000000000000000",
                DeepState::Green
            )
            .contains("speaks for")
        );
    }

    #[test]
    fn coverage_forge_loop_proven_and_cache() {
        assert_eq!(parse_workflow_needs("name: empty\n").len(), 0);
        let complex_yaml = "\
jobs:
  # comment line
  empty_job:
  a:
    runs-on: ubuntu-latest
    needs: [
      x,
      y
    ]
  b:
    runs-on: ubuntu-latest
    needs: \"\"
  c:
    runs-on: ubuntu-latest
    needs:
      - a
    timeout-minutes: 5
";
        let dag = parse_workflow_needs(complex_yaml);
        assert_eq!(dag.get("a").map(Vec::len), Some(2));
        assert_eq!(dag.get("b").map(Vec::len), Some(0));
        assert_eq!(dag.get("c").map(Vec::len), Some(1));
        assert_eq!(dag.get("empty_job").map(Vec::len), Some(0));

        assert!(parse_loop_spans("[]", 0, &dag).is_err());
        assert!(
            parse_loop_spans(
                r#"{"jobs":[{"conclusion":"success"},{"name":"c","status":"completed","conclusion":"skipped"}]}"#,
                0,
                &dag,
            )
            .is_err()
        );
        assert_eq!(compute_critical_path(&[], &BTreeMap::new(), &[]).1.len(), 0);

        let dir = TempDir::new("cov-loop-proven");
        assert_eq!(
            collect_artifact_gates(Some(&dir.path().join("nope"))).len(),
            0
        );
        let bad_tdir = dir.path().join("bad_t");
        dir.write(
            "bad_t/timing.jsonl",
            "{\"seconds\":1.0}\n{\"key\":\"a\"}\n{\"key\":\"a\",\"seconds\":-1.0}\n",
        );
        assert_eq!(collect_artifact_gates(Some(&bad_tdir)).len(), 0);
        let mut collected = Vec::new();
        collect_files_named(&dir.path().join("nope2"), "timing.jsonl", &mut collected);
        assert_eq!(collected.len(), 0);

        let missing_wf = evaluate_forge_loop(
            &ForgeLoopOptions {
                root: dir.path().to_path_buf(),
                workflow: dir.path().join("missing.yml"),
                jobs_status: 0,
                artifacts: None,
                place: String::from("pull-request"),
                report: None,
            },
            Some("{}"),
        );
        assert_eq!(missing_wf.exit_code, 0);
        let wf = dir.write("ci.yml", "jobs:\n  build:\n    runs-on: ubuntu-latest\n");
        let no_jobs = evaluate_forge_loop(
            &ForgeLoopOptions {
                root: dir.path().to_path_buf(),
                workflow: wf.clone(),
                jobs_status: 0,
                artifacts: None,
                place: String::from("pull-request"),
                report: None,
            },
            None,
        );
        assert_eq!(no_jobs.exit_code, 0);
        dir.write(THRESHOLDS_PATH, "[ceilings.loop]\nci_seconds = 5\n");
        let over_pr_rep = evaluate_forge_loop(
            &ForgeLoopOptions {
                root: dir.path().to_path_buf(),
                workflow: wf,
                jobs_status: 0,
                artifacts: None,
                place: String::from("pull-request"),
                report: Some(PathBuf::from("loop.jsonl")),
            },
            Some(
                r#"{"jobs":[{"name":"build","status":"completed","conclusion":"success","started_at":"2026-04-15T10:00:00Z","completed_at":"2026-04-15T10:00:10Z"}]}"#,
            ),
        );
        assert_eq!(over_pr_rep.exit_code, 1);
        let empty_wp_v = judge_loop_reading(Some(5.0), Some(1.0), None, "pull-request", "");
        assert_eq!(empty_wp_v.exit_code, 0);

        assert!(read_merge_head(dir.path(), None).is_err());
        assert!(read_merge_head(dir.path(), Some("abc")).is_err());
        record_already_proven(dir.path(), &dir.path().join("p.json"), None);
        assert!(!dir.path().join("p.json").exists());

        let repo = TempDir::new("cov-proven-repo");
        let _base = init_git_repo(&repo);
        git_ok(repo.path(), &["checkout", "-b", "feat/x"]);
        repo.write("f.txt", "v2\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "feat"]);
        let pr_sha = git_ok(repo.path(), &["rev-parse", "HEAD"]);
        git_ok(repo.path(), &["checkout", "main"]);
        repo.write("other.txt", "diff\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "main moved"]);
        git_ok(repo.path(), &["merge", "--no-ff", "feat/x", "-m", "merge"]);

        assert!(preflight_proven(repo.path(), "1", None, 3600.0, Some(&pr_sha)).is_err());
        assert!(preflight_proven(repo.path(), "1", None, -1.0, Some(&pr_sha)).is_err());

        let repo_eq = TempDir::new("cov-proven-eq");
        let _b2 = init_git_repo(&repo_eq);
        git_ok(repo_eq.path(), &["checkout", "-b", "feat/y"]);
        repo_eq.write("y.txt", "1\n");
        git_ok(repo_eq.path(), &["add", "."]);
        git_ok(repo_eq.path(), &["commit", "-m", "y"]);
        let y_sha = git_ok(repo_eq.path(), &["rev-parse", "HEAD"]);
        git_ok(repo_eq.path(), &["checkout", "main"]);
        git_ok(
            repo_eq.path(),
            &["merge", "--no-ff", "feat/y", "-m", "merge y"],
        );
        assert!(preflight_proven(repo_eq.path(), "1", None, 3600.0, None).is_ok());

        assert!(run_matches_common(&JsonValue::Object(vec![]), "o/r", &y_sha).is_none());
        assert!(run_matches_branch(&JsonValue::Object(vec![]), "main"));
        assert!(!run_matches_branch(
            &JsonValue::Object(vec![(String::from("pull_requests"), JsonValue::I64(1))]),
            "main"
        ));

        let messy_runs = format!(
            r#"{{"workflow_runs":[
                123,
                {{"id":1,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{y_sha}","pull_requests":[{{"base":{{"ref":"other"}}}}]}},
                {{"id":2,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{y_sha}"}},
                {{"id":3,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{y_sha}","run_started_at":"2026-04-15T10:00:00Z"}},
                {{"id":4,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{y_sha}","created_at":"2020-01-01T00:00:00Z"}}
            ]}}"#
        );
        let sel_none = select_already_proven(
            &AlreadyProvenSelectOptions {
                root: repo_eq.path().to_path_buf(),
                repository: String::from("o/r"),
                base_branch: String::from("main"),
                attempt: String::from("1"),
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                head: None,
                output: None,
            },
            Some(&messy_runs),
        );
        assert!(sel_none.contains("no qualifying"));

        let mut jfiles = Vec::new();
        collect_jsonl_files(&repo_eq.path().join("no_dir"), &mut jfiles);
        assert_eq!(jfiles.len(), 0);
        repo_eq.write(
            "tdir/sub/a.jsonl",
            "{\"key\":\"lint\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0}\n",
        );
        collect_jsonl_files(&repo_eq.path().join("tdir"), &mut jfiles);
        assert_eq!(jfiles.len(), 1);

        assert!(
            validate_timings_for_proven(
                &repo_eq.path().join("missing_t"),
                "",
                &BTreeSet::new(),
                "1"
            )
            .is_err()
        );
        let empty_t = repo_eq.path().join("empty_t");
        assert!(fs::create_dir_all(&empty_t).is_ok());
        assert!(validate_timings_for_proven(&empty_t, "", &BTreeSet::new(), "1").is_err());
        assert!(
            validate_timings_for_proven(&repo_eq.path().join("tdir"), "", &BTreeSet::new(), "1")
                .is_ok()
        );

        let proven_file = repo_eq.path().join("proven.json");
        record_already_proven(repo_eq.path(), &proven_file, None);
        let run_arr = repo_eq.write("run_arr.json", "[]");
        let run_bad = repo_eq.write("run_bad.json", r#"{"id":1}"#);
        let run_old = repo_eq.write(
            "run_old.json",
            &format!(
                r#"{{"id":1,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{y_sha}","created_at":"2020-01-01T00:00:00Z"}}"#
            ),
        );
        let run_ok = repo_eq.write(
            "run_ok.json",
            &format!(
                r#"{{"id":1,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{y_sha}","created_at":"2026-04-15T10:00:00Z"}}"#
            ),
        );
        let prov_arr = repo_eq.write("prov_arr.json", "[]");
        let prov_bad = repo_eq.write("prov_bad.json", r#"{"schema":999}"#);

        let mk_judge = |attempt: &str, rp: &Path, pp: &Path, td: &Path| {
            judge_already_proven(&AlreadyProvenJudgeOptions {
                root: repo_eq.path().to_path_buf(),
                repository: String::from("o/r"),
                attempt: attempt.to_owned(),
                run_path: rp.to_path_buf(),
                proven_path: pp.to_path_buf(),
                timings_dir: td.to_path_buf(),
                head: None,
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                output: None,
            })
        };
        assert!(
            mk_judge("2", &run_ok, &proven_file, &repo_eq.path().join("tdir")).contains("attempt")
        );
        assert!(
            mk_judge("1", &run_arr, &proven_file, &repo_eq.path().join("tdir"))
                .contains("not an object")
        );
        assert!(
            mk_judge("1", &run_bad, &proven_file, &repo_eq.path().join("tdir"))
                .contains("does not match")
        );
        assert!(
            mk_judge("1", &run_old, &proven_file, &repo_eq.path().join("tdir"))
                .contains("age window")
        );
        assert!(
            mk_judge("1", &run_ok, &prov_arr, &repo_eq.path().join("tdir"))
                .contains("not an object")
        );
        assert!(
            mk_judge("1", &run_ok, &prov_bad, &repo_eq.path().join("tdir"))
                .contains("does not match HEAD")
        );
        assert!(
            mk_judge("1", &run_ok, &proven_file, &repo_eq.path().join("tdir"))
                .contains("missing passing tier0")
        );

        repo_eq.write(
            "justfile",
            "tier1_gates := \"lint test\"\ntier1_sharded := \"test\"\ntier1_jobs := \"test rest\"\n",
        );
        repo_eq.write(
            "tdir2/tier0.jsonl",
            "{\"key\":\"tier0\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0,\"run\":\"1\"}\n",
        );
        assert!(
            mk_judge("1", &run_ok, &proven_file, &repo_eq.path().join("tdir2"))
                .contains("missing passing timing")
        );

        assert_eq!(path_bytes(&dir.path().join("no_such_path")), 0);
        let one_file = dir.write("single.bin", "abcd");
        assert_eq!(path_bytes(&one_file), 4);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = dir.path().join("dangling");
            assert!(symlink(dir.path().join("nowhere"), &link).is_ok());
            assert_eq!(path_bytes(&link), 0);
            let nested = dir.path().join("nested_cache/inner");
            assert!(fs::create_dir_all(&nested).is_ok());
            dir.write("nested_cache/inner/f.bin", "123");
            assert_eq!(path_bytes(&dir.path().join("nested_cache")), 3);
            let unreadable = dir.path().join("unreadable_cache/sub");
            assert!(fs::create_dir_all(&unreadable).is_ok());
            assert!(fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).is_ok());
            let _ = path_bytes(&dir.path().join("unreadable_cache"));
            let _ = fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o755));
        }
        assert_eq!(
            ci_cache_paths_from_binding("## Speed\n- Shards: 2\n").len(),
            0
        );
        let miss_rep = run_cache_restore(&CacheRestoreOptions {
            root: dir.path().to_path_buf(),
            report: Some(PathBuf::from("c1.jsonl")),
            hit: Some(String::new()),
            paths: vec![String::from("no_such_cache_file")],
        });
        assert!(miss_rep.line.contains("cold miss"));
        let other_rep = run_cache_restore(&CacheRestoreOptions {
            root: dir.path().to_path_buf(),
            report: Some(PathBuf::from("c2.jsonl")),
            hit: Some(String::from("custom")),
            paths: vec![String::from("single.bin")],
        });
        assert!(other_rep.line.contains("restored 4 bytes"));
    }

    #[test]
    fn coverage_report_red_changed_service() {
        assert!(parse_shared_reports(Some("# No section\n")).is_err());
        assert!(
            parse_shared_reports(Some(
                "## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `<name>` | `just p` | `a` | `just r1`, `just r2` | `just r1` |\n"
            ))
            .is_err()
        );

        let dir = TempDir::new("cov-report");
        let existing_lock = dir.write("held.lock", &format!("{}\n", std::process::id()));
        assert!(FileLockGuard::acquire(existing_lock, Duration::from_millis(30)).is_err());
        assert!(
            FileLockGuard::acquire(dir.path().join("no_dir/a.lock"), Duration::from_millis(10))
                .is_err()
        );

        dir.write(BINDING_PATH, "# No shared reports\n");
        assert_eq!(
            run_shared_report(&ReportOptions {
                root: dir.path().to_path_buf(),
                name: String::from("r"),
                reader: None,
                produce: None,
                path: None,
                reuse_tree: false,
            })
            .exit_code,
            1
        );
        dir.write(
            BINDING_PATH,
            "## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `r` | `just p` | `out.txt` | `just r1`, `just r2` | `just r1` |\n",
        );
        assert_eq!(
            run_shared_report(&ReportOptions {
                root: dir.path().to_path_buf(),
                name: String::from("unknown"),
                reader: None,
                produce: None,
                path: None,
                reuse_tree: false,
            })
            .exit_code,
            1
        );
        assert!(
            resolve_report_spec(&ReportOptions {
                root: dir.path().to_path_buf(),
                name: String::from("r"),
                reader: Some(String::from("r1")),
                produce: None,
                path: Some(String::from("out.txt")),
                reuse_tree: false,
            })
            .is_ok()
        );

        let wait_log = dir.path().join("wait.log");
        let r_dir = TempDir::new("cov-rep-runid");
        init_git_repo(&r_dir);
        r_dir.write("p.out", "x\n");
        let rep_opts = ReportOptions {
            root: r_dir.path().to_path_buf(),
            name: String::from("rep1"),
            reader: None,
            produce: Some(String::from("sh -c 'printf \"x\\n\" > p.out'")),
            path: Some(String::from("p.out")),
            reuse_tree: false,
        };
        let first = run_shared_report_with(
            &rep_opts,
            Duration::from_secs(5),
            "run-42",
            false,
            wait_log.to_str(),
        );
        assert_eq!(first.exit_code, 0);
        let second =
            run_shared_report_with(&rep_opts, Duration::from_secs(5), "run-42", false, None);
        assert_eq!(second.exit_code, 0);
        r_dir.write("changed.txt", "dirty\n");
        let third =
            run_shared_report_with(&rep_opts, Duration::from_secs(5), "run-42", false, None);
        assert!(third.stderr.contains("produced again"));

        let missing_bin = run_shared_report(&ReportOptions {
            root: r_dir.path().to_path_buf(),
            name: String::from("nobin"),
            reader: None,
            produce: Some(String::from("__ratchet_no_such_binary_xyz__")),
            path: None,
            reuse_tree: false,
        });
        assert_eq!(missing_bin.exit_code, 1);
        let empty_prod = run_shared_report(&ReportOptions {
            root: r_dir.path().to_path_buf(),
            name: String::from("emptyprod"),
            reader: None,
            produce: Some(String::new()),
            path: None,
            reuse_tree: false,
        });
        assert_eq!(empty_prod.exit_code, 1);
        let no_paths_ok = run_shared_report(&ReportOptions {
            root: r_dir.path().to_path_buf(),
            name: String::from("nopaths"),
            reader: None,
            produce: Some(String::from("true")),
            path: None,
            reuse_tree: false,
        });
        assert_eq!(no_paths_ok.exit_code, 0);
        assert_eq!(no_paths_ok.stdout, "");

        let blocked_state = TempDir::new("cov-rep-blocked");
        blocked_state.write(STATE_DIR, "not a dir");
        assert_eq!(
            run_shared_report(&ReportOptions {
                root: blocked_state.path().to_path_buf(),
                name: String::from("r"),
                reader: None,
                produce: Some(String::from("true")),
                path: None,
                reuse_tree: false,
            })
            .exit_code,
            1
        );

        let locked_dir = TempDir::new("cov-rep-locked");
        locked_dir.write(
            ".ratchet/reports/r-1of1.lock",
            &format!("{}\n", std::process::id()),
        );
        let timed_out = run_shared_report_with(
            &ReportOptions {
                root: locked_dir.path().to_path_buf(),
                name: String::from("r"),
                reader: None,
                produce: Some(String::from("true")),
                path: None,
                reuse_tree: false,
            },
            Duration::from_millis(20),
            "",
            false,
            None,
        );
        assert_eq!(timed_out.exit_code, 1);

        assert!(parse_parallel_status_line("parallel: a: red (exit 1) in x.ys").is_none());
        let lines_vec = vec![String::from("a"), String::from("b"), String::from("c")];
        assert_eq!(tail_lines(&lines_vec, 2), vec![RED_GATES_CLIPPED, "b", "c"]);
        let red_j = format_red_gates(
            "\n{\"kind\":\"cache\"}\n{\"seconds\":1}\n{\"key\":\"k\",\"status\":\"red\",\"exit\":1}\n",
            5,
        );
        assert_eq!(red_j, Some(String::from("k")));

        let nongit = TempDir::new("cov-changed-nongit");
        let ng_res = run_changed(&ChangedOptions {
            root: nongit.path().to_path_buf(),
            command: vec![String::from("true")],
        });
        assert_eq!(ng_res.exit_code, 0);
        let empty_cmd = run_changed(&ChangedOptions {
            root: r_dir.path().to_path_buf(),
            command: Vec::new(),
        });
        assert_eq!(empty_cmd.exit_code, 2);

        assert!(parse_service_url("ftp://127.0.0.1:80/x").is_err());
        assert!(parse_service_url("http://127.0.0.1/x").is_ok_and(|u| u.port == 80));
        let _ = probe_ready_url("http://[::1]:1/", Duration::from_millis(50));
        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|srv| {
            let port = srv.local_addr().map_or(0, |a| a.port());
            let handle = thread::spawn(move || {
                let _ = srv.accept().map(|(mut stream, _)| {
                    let _ = stream.write_all(
                        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n",
                    );
                });
            });
            let res = probe_ready_url(&format!("http://127.0.0.1:{port}/"), Duration::from_secs(1));
            let _ = handle.join();
            assert!(res.is_err());
            true
        }));
        assert!(!is_url_listening("not-a-url"));
        assert!(!is_url_listening("http://nonexistent.invalid:9999/"));

        let short_log = dir.write("short.log", "line 1\nline 2\n");
        assert!(format_boot_tail(&short_log, false).len() >= 3);
        assert!(!contains_word_token("hello", ""));
        assert!(!contains_word_token("foobar foo", "bar"));

        let empty_log = dir.write("empty_refuse.log", "something else\n");
        assert_ne!(
            evaluate_refusal(
                "TOKEN",
                true,
                &ReadyPollResult {
                    not_ready: None,
                    exited: false,
                    early_code: None,
                },
                &empty_log,
                1.0,
            )
            .len(),
            0
        );
        assert_ne!(
            evaluate_refusal(
                "TOKEN",
                false,
                &ReadyPollResult {
                    not_ready: Some(String::from("timeout")),
                    exited: false,
                    early_code: None,
                },
                &empty_log,
                1.0,
            )
            .len(),
            0
        );
        assert_ne!(
            evaluate_refusal(
                "TOKEN",
                false,
                &ReadyPollResult {
                    not_ready: Some(String::from("exited")),
                    exited: true,
                    early_code: Some(0),
                },
                &empty_log,
                1.0,
            )
            .len(),
            0
        );
        assert_ne!(
            evaluate_refusal(
                "TOKEN",
                false,
                &ReadyPollResult {
                    not_ready: Some(String::from("exited")),
                    exited: true,
                    early_code: Some(2),
                },
                &empty_log,
                1.0,
            )
            .len(),
            0
        );

        let invalid_url = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("true"),
            ready: String::from("ftp://127.0.0.1:99/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: vec![String::from("TOK=bad")],
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(invalid_url.exit_code, 1);

        let empty_boot = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::new(),
            ready: String::from("http://127.0.0.1:{port}/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(empty_boot.exit_code, 1);

        let retry_exited = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("sh -c 'exit 1'"),
            ready: String::from("http://127.0.0.1:{port}/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(retry_exited.exit_code, 1);

        let tcp_boot = dir.write(
            "tcp_srv.py",
            "import socket, sys, time\ns = socket.socket()\ns.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\ns.bind(('127.0.0.1', int(sys.argv[1])))\ns.listen(5)\ntime.sleep(10)\n",
        );
        let no_probe_cmd = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("python3 {} {{port}}", tcp_boot.display()),
            ready: String::from("tcp://127.0.0.1:{port}"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(no_probe_cmd.exit_code, 0);

        let bad_probe = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("python3 {} {{port}}", tcp_boot.display()),
            ready: String::from("tcp://127.0.0.1:{port}"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![String::from("__ratchet_no_such_probe_xyz__")],
        });
        assert_eq!(bad_probe.exit_code, 127);

        let linger_boot = dir.write(
            "linger.py",
            "import os, socket, sys, time\np = int(sys.argv[1])\nif os.fork() == 0:\n    os.setsid()\n    s = socket.socket()\n    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n    s.bind(('127.0.0.1', p))\n    s.listen(5)\n    time.sleep(2.5)\n    s.close()\n    os._exit(0)\ntime.sleep(5)\n",
        );
        let still_answers = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("python3 {} {{port}}", linger_boot.display()),
            ready: String::from("tcp://127.0.0.1:{port}"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![String::from("true")],
        });
        assert_eq!(still_answers.exit_code, 1);
        assert!(
            still_answers
                .problems
                .iter()
                .any(|p| p.contains("still answers after the stop"))
        );
    }

    #[test]
    fn coverage_final_remaining_branches() {
        assert!(parse_json_stream("\"a\\\"b\" \"c\"").is_some_and(|v| v.len() == 2));
        assert!(pick_free_port().is_ok());

        let dir = TempDir::new("cov-final");
        dir.write("sub/a/one.txt", "1");
        assert_eq!(
            expand_glob_paths(dir.path(), "sub/a/one.txt/*.txt").len(),
            0
        );
        assert_ne!(expand_glob_paths(Path::new("."), "./*.toml").len(), 0);

        assert_eq!(
            justfile_plain_var("export_var := \"ok\"\n", "export_var"),
            Some(String::from("ok"))
        );
        assert!(
            justfile_echoed_recipe(
                "bar := \"1\"\nbar:\n    echo a\n\nnext:\n    echo b\n",
                "bar"
            )
            .is_some()
        );
        assert_eq!(
            waiting_gates(
                "## Gates\n| Gate | Notes |\n| --- | --- |\n| `a` | `x` |\n",
                "",
            )
            .len(),
            0
        );
        let empty_dir = TempDir::new("cov-empty-dir");
        assert!(select_ci_job(empty_dir.path(), "nope", false).is_err());

        let mut sink = Vec::new();
        assert!(
            run_budget(
                &BudgetOptions {
                    root: dir.path().to_path_buf(),
                    key: String::from("lint"),
                    file: PathBuf::from(THRESHOLDS_PATH),
                    report: Some(PathBuf::from("t.jsonl")),
                    tier: None,
                    over: OverPolicy::Block,
                    work: Vec::new(),
                    set_headroom: Some(1.25),
                    command: Some(vec![String::from("false")]),
                },
                &mut sink,
            )
            .is_ok_and(|r| r.exit_code != 0)
        );

        assert_eq!(parse_first_parent_log("\tonly subject\n", &[]).len(), 0);

        let yaml_extra = "\
jobs:
  a:
    needs: [
      x,
      y
    ]
    timeout-minutes: 5
  b:
    needs:
      ignored_key: 1
      - a
";
        let dag = parse_workflow_needs(yaml_extra);
        assert_eq!(dag.get("a").map(Vec::len), Some(2));
        assert_eq!(dag.get("b").map(Vec::len), Some(1));

        let over_empty_wp = judge_loop_reading(Some(5.0), Some(10.0), None, "", "pull-request");
        assert_eq!(over_empty_wp.exit_code, 1);

        let repo_shallow = TempDir::new("cov-shallow");
        let _b = init_git_repo(&repo_shallow);
        git_ok(repo_shallow.path(), &["checkout", "-b", "feat/s"]);
        repo_shallow.write("s.txt", "1\n");
        git_ok(repo_shallow.path(), &["add", "."]);
        git_ok(repo_shallow.path(), &["commit", "-m", "s"]);
        let s_sha = git_ok(repo_shallow.path(), &["rev-parse", "HEAD"]);
        git_ok(repo_shallow.path(), &["checkout", "main"]);
        git_ok(
            repo_shallow.path(),
            &["merge", "--no-ff", "feat/s", "-m", "merge s"],
        );
        let zero_sha = "0".repeat(40);
        assert!(
            resolve_merge_head(
                repo_shallow.path(),
                zero_sha.clone(),
                &[s_sha.as_str(), zero_sha.as_str()],
                None,
            )
            .is_err()
        );

        let runs_miss_and_no_created = format!(
            r#"{{"workflow_runs":[
                {{"id":0,"repository":{{"full_name":"o/r"}}}},
                {{"id":5,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{s_sha}","updated_at":"2026-04-15T10:00:00Z"}}
            ]}}"#
        );
        let sel_res = select_already_proven(
            &AlreadyProvenSelectOptions {
                root: repo_shallow.path().to_path_buf(),
                repository: String::from("o/r"),
                base_branch: String::from("main"),
                attempt: String::from("1"),
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                head: None,
                output: None,
            },
            Some(&runs_miss_and_no_created),
        );
        assert!(sel_res.contains("no qualifying"));

        let prov_f = repo_shallow.path().join("proven.json");
        record_already_proven(repo_shallow.path(), &prov_f, None);
        let run_f = repo_shallow.write(
            "run_ok.json",
            &format!(
                r#"{{"id":9,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{s_sha}","created_at":"2026-04-15T10:00:00Z"}}"#
            ),
        );
        repo_shallow.write("justfile", "# invalid justfile without tier1\n");
        repo_shallow.write(
            "t_bad_jf/tier0.jsonl",
            "{\"key\":\"tier0\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0,\"run\":\"9\"}\n",
        );
        let j_bad_jf = judge_already_proven(&AlreadyProvenJudgeOptions {
            root: repo_shallow.path().to_path_buf(),
            repository: String::from("o/r"),
            attempt: String::from("1"),
            run_path: run_f.clone(),
            proven_path: prov_f.clone(),
            timings_dir: repo_shallow.path().join("t_bad_jf"),
            head: None,
            max_age: 3600.0,
            now: Some(String::from("2026-04-15T10:10:00Z")),
            output: None,
        });
        assert!(j_bad_jf.contains("skip:"));

        repo_shallow.write(
            "justfile",
            "tier1_gates := \"lint\"\ntier1_sharded := \"\"\ntier1_jobs := \"lint\"\n",
        );
        repo_shallow.write(
            "t_ok_jf/tier0.jsonl",
            "{\"key\":\"tier0\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0,\"run\":\"9\"}\n{\"key\":\"lint\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0,\"run\":\"9\"}\n",
        );
        let j_ok_jf = judge_already_proven(&AlreadyProvenJudgeOptions {
            root: repo_shallow.path().to_path_buf(),
            repository: String::from("o/r"),
            attempt: String::from("1"),
            run_path: run_f,
            proven_path: prov_f,
            timings_dir: repo_shallow.path().join("t_ok_jf"),
            head: None,
            max_age: 3600.0,
            now: Some(String::from("2026-04-15T10:10:00Z")),
            output: None,
        });
        assert!(j_ok_jf.contains("skip:"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_dir = dir.path().join("sym_cache");
            assert!(fs::create_dir_all(&sym_dir).is_ok());
            assert!(symlink(dir.path().join("nowhere"), sym_dir.join("dead")).is_ok());
            assert_eq!(path_bytes(&sym_dir), 0);
        }

        assert!(
            parse_shared_reports(Some(
                "## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| <name> | `just p` | `a` | `just r1`, `just r2` | `just r1` |\n"
            ))
            .is_err()
        );

        assert_eq!(tail_lines(&[], 5).len(), 0);

        let empty_cmd_with_base = run_changed(&ChangedOptions {
            root: repo_shallow.path().to_path_buf(),
            command: Vec::new(),
        });
        assert_eq!(empty_cmd_with_base.exit_code, 2);

        assert!(parse_service_url("http://[::1]:8080/x").is_ok_and(|u| {
            assert_eq!(format_http_host_header(&u), "[::1]:8080");
            true
        }));

        let short_log = dir.write("short2.log", "line 1\nline 2\n");
        assert!(format_boot_tail(&short_log, true).len() >= 3);

        let bad_bind_opts = WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("true"),
            ready: String::from("http://127.0.0.1:{port}/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        };
        let (bind_code, _, _) =
            attempt_with_service_on(&bad_bind_opts, true, None, "999.999.999.999:0");
        assert_eq!(bind_code, 1);

        let missing_root_opts = WithServiceOptions {
            root: dir.path().join("no_such_cwd_xyz"),
            boot: String::from("true"),
            ready: String::from("http://127.0.0.1:{port}/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        };
        let (spawn_code, _, _) =
            attempt_with_service_on(&missing_root_opts, true, None, "127.0.0.1:0");
        assert_eq!(spawn_code, 1);
    }

    #[test]
    fn coverage_zero_hit_closures() {
        let dir = TempDir::new("cov-closures");
        let file_as_dir = dir.write("file_as_dir", "x");
        assert!(ensure_parent_dir(&file_as_dir.join("sub.txt")).is_err());

        assert!(env_non_empty("PATH").is_some());
        assert!(env_non_empty("__RATCHET_UNSET_ENV_XYZ__").is_none());
        assert_eq!(env_non_empty_or("__RATCHET_UNSET_ENV_XYZ__", "def"), "def");
        assert!(is_truthy_ci("true"));
        assert!(!is_truthy_ci("0"));
        assert!(!is_truthy_ci("false"));
        assert!(!is_truthy_ci(""));
        assert_eq!(expand_tilde_with_home("~/a", None), PathBuf::from("~/a"));
        assert_eq!(expand_tilde_with_home("~", None), PathBuf::from("~"));

        let bad_toml_dir = TempDir::new("cov-bad-toml");
        bad_toml_dir.write(CONFIG_FILENAME, "[[[broken");
        assert!(shape_from_ratchet_toml(bad_toml_dir.path(), false).is_err());
        assert!(select_ci_job(bad_toml_dir.path(), "a", false).is_err());

        let bad_jobs_dir = TempDir::new("cov-bad-jobs");
        bad_jobs_dir.write(
            "justfile",
            "tier1_gates := \"a\"\ntier1_sharded := \"\"\ntier1_jobs := \"bogus\"\n",
        );
        assert!(select_ci_job(bad_jobs_dir.path(), "a", false).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let unrd_dir = TempDir::new("cov-unreadable-jf");
            let jf = unrd_dir.write("justfile", "tier1_gates := \"a\"\n");
            assert!(fs::set_permissions(&jf, fs::Permissions::from_mode(0o000)).is_ok());
            assert!(shape_ci_jobs(unrd_dir.path(), false).is_err());
            assert!(select_ci_job(unrd_dir.path(), "a", false).is_err());
            let _ = fs::set_permissions(&jf, fs::Permissions::from_mode(0o644));
        }

        let alone_dir = TempDir::new("cov-alone-err");
        alone_dir.write(
            "justfile",
            "tier1_gates := \"a\"\ntier1_sharded := \"\"\ntier1_jobs := \"a\"\n",
        );
        assert!(
            run_ci_job(&CiRunJobOptions {
                root: alone_dir.path().to_path_buf(),
                name: String::from("a"),
                deep: false,
                runner: String::from("__ratchet_no_such_runner_xyz__"),
                jobs: None,
                report: None,
            })
            .is_err()
        );

        let tiered_outcome = BudgetOutcome {
            key: String::from("k"),
            seconds: 1.0,
            ceiling: Some(5.0),
            tier: Some(String::from("tier1")),
            exit_code: 0,
            blocks: true,
        };
        assert!(tiered_outcome.format_line().contains("of tier1"));

        let mut doubts = Vec::new();
        let pr_no_num = JsonValue::Object(vec![
            (
                String::from("head"),
                JsonValue::Object(vec![
                    (String::from("ref"), JsonValue::Str(String::from("feat/b"))),
                    (String::from("sha"), JsonValue::Str("b".repeat(40))),
                    (
                        String::from("repo"),
                        JsonValue::Object(vec![(
                            String::from("full_name"),
                            JsonValue::Str(String::from("o/r")),
                        )]),
                    ),
                ]),
            ),
            (
                String::from("base"),
                JsonValue::Object(vec![(
                    String::from("ref"),
                    JsonValue::Str(String::from("other")),
                )]),
            ),
            (String::from("state"), JsonValue::Str(String::from("open"))),
        ]);
        collect_pr_doubts(
            &PullSpec {
                number: 10,
                sha: "b".repeat(40),
                branch: String::from("feat/b"),
                base: String::from("main"),
                repository: String::from("o/r"),
            },
            &[pr_no_num],
            &mut doubts,
        );
        assert_ne!(doubts.len(), 0);

        let repo = TempDir::new("cov-closures-repo");
        let sha1 = init_git_repo(&repo);
        let str_id_items = vec![
            JsonValue::Object(vec![
                (String::from("id"), JsonValue::Str(String::from("101"))),
                (String::from("name"), JsonValue::Str(String::from("d1"))),
                (
                    String::from("head_repository"),
                    JsonValue::Object(vec![(
                        String::from("full_name"),
                        JsonValue::Str(String::from("o/r")),
                    )]),
                ),
                (String::from("event"), JsonValue::Str(String::from("push"))),
                (
                    String::from("status"),
                    JsonValue::Str(String::from("in_progress")),
                ),
                (String::from("head_sha"), JsonValue::Str(sha1.clone())),
                (
                    String::from("created_at"),
                    JsonValue::Str(String::from("2026-04-15T10:00:00Z")),
                ),
            ]),
            JsonValue::Object(vec![
                (String::from("id"), JsonValue::U64(102)),
                (String::from("name"), JsonValue::Str(String::from("d2"))),
                (
                    String::from("head_repository"),
                    JsonValue::Object(vec![(
                        String::from("full_name"),
                        JsonValue::Str(String::from("o/r")),
                    )]),
                ),
                (String::from("event"), JsonValue::Str(String::from("push"))),
                (
                    String::from("status"),
                    JsonValue::Str(String::from("in_progress")),
                ),
                (String::from("head_sha"), JsonValue::Str(sha1.clone())),
                (
                    String::from("created_at"),
                    JsonValue::Str(String::from("2026-04-15T11:00:00Z")),
                ),
            ]),
        ];
        let parsed = parse_deep_runs(&str_id_items, "o/r").unwrap_or_default();
        assert_eq!(parsed.len(), 2);
        let chain = git_first_parent_chain(repo.path(), &sha1, &[]);
        let _ = deep_reading(&chain, &parsed);

        let dag = parse_workflow_needs(
            "jobs:\n  a:\n    runs-on: u\n  b:\n    runs-on: u\n  c:\n    needs: [a, b]\n    runs-on: u\n",
        );
        let order = topological_sort(&dag).unwrap_or_default();
        let spans = vec![
            JobSpan {
                name: String::from("a (1)"),
                wf_job: String::from("a"),
                created_at: None,
                started_at: 0,
                completed_at: 1_000_000,
                seconds: 1.0,
                wait: 0.0,
            },
            JobSpan {
                name: String::from("a (2)"),
                wf_job: String::from("a"),
                created_at: None,
                started_at: 0,
                completed_at: 3_000_000,
                seconds: 3.0,
                wait: 0.0,
            },
            JobSpan {
                name: String::from("b"),
                wf_job: String::from("b"),
                created_at: None,
                started_at: 0,
                completed_at: 2_000_000,
                seconds: 2.0,
                wait: 0.0,
            },
            JobSpan {
                name: String::from("c"),
                wf_job: String::from("c"),
                created_at: None,
                started_at: 3_000_000,
                completed_at: 4_000_000,
                seconds: 1.0,
                wait: 0.0,
            },
        ];
        let (wp_secs, _) = compute_critical_path(&spans, &dag, &order);
        assert!(wp_secs >= 4.0);

        git_ok(repo.path(), &["checkout", "-b", "feat/pr2"]);
        repo.write("p.txt", "1\n");
        git_ok(repo.path(), &["add", "."]);
        git_ok(repo.path(), &["commit", "-m", "pr2"]);
        let pr2 = git_ok(repo.path(), &["rev-parse", "HEAD"]);
        git_ok(repo.path(), &["checkout", "main"]);
        git_ok(
            repo.path(),
            &["merge", "--no-ff", "feat/pr2", "-m", "merge pr2"],
        );
        assert!(preflight_proven(repo.path(), "1", Some("not-a-date"), 3600.0, None).is_err());

        let sel_opts = AlreadyProvenSelectOptions {
            root: repo.path().to_path_buf(),
            repository: String::from("o/r"),
            base_branch: String::from("main"),
            attempt: String::from("1"),
            max_age: 3600.0,
            now: Some(String::from("2026-04-15T10:10:00Z")),
            head: None,
            output: None,
        };
        assert!(select_already_proven(&sel_opts, None).contains("could not be read"));
        assert!(select_already_proven(&sel_opts, Some("{bad")).contains("malformed"));
        assert!(select_already_proven(&sel_opts, Some("{}")).contains("not a list"));
        let two_runs = format!(
            r#"{{"workflow_runs":[
                {{"id":10,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{pr2}","created_at":"2026-04-15T10:00:00Z"}},
                {{"id":11,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{pr2}","created_at":"2026-04-15T10:05:00Z"}}
            ]}}"#
        );
        assert!(select_already_proven(&sel_opts, Some(&two_runs)).contains("candidate 11"));
        assert!(parse_jsonl_strict(&repo.path().join("missing.jsonl")).is_err());

        let prov_ok = repo.path().join("prov_ok.json");
        record_already_proven(repo.path(), &prov_ok, None);
        let bad_json = repo.write("bad.json", "{bad");
        let run_no_ts = repo.write(
            "run_nots.json",
            &format!(
                r#"{{"id":11,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{pr2}"}}"#
            ),
        );
        let run_valid = repo.write(
            "run_valid.json",
            &format!(
                r#"{{"id":11,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{pr2}","created_at":"2026-04-15T10:05:00Z"}}"#
            ),
        );
        let tdir = repo.path().join("tdir");
        repo.write(
            "tdir/tier0.jsonl",
            "{\"key\":\"tier0\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0,\"run\":\"11\"}\n",
        );
        let run_judge = |rp: &Path, pp: &Path| {
            judge_already_proven(&AlreadyProvenJudgeOptions {
                root: repo.path().to_path_buf(),
                repository: String::from("o/r"),
                attempt: String::from("1"),
                run_path: rp.to_path_buf(),
                proven_path: pp.to_path_buf(),
                timings_dir: tdir.clone(),
                head: None,
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                output: None,
            })
        };
        assert!(
            run_judge(&repo.path().join("no_run.json"), &prov_ok).contains("could not be read")
        );
        assert!(run_judge(&bad_json, &prov_ok).contains("malformed"));
        assert!(run_judge(&run_no_ts, &prov_ok).contains("age window"));
        assert!(
            run_judge(&run_valid, &repo.path().join("no_prov.json")).contains("could not be read")
        );
        assert!(run_judge(&run_valid, &bad_json).contains("malformed"));

        let thr_path = repo.write(THRESHOLDS_PATH, "[[[broken");
        assert!(run_judge(&run_valid, &prov_ok).contains("invalid"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(fs::set_permissions(&thr_path, fs::Permissions::from_mode(0o000)).is_ok());
            assert!(run_judge(&run_valid, &prov_ok).contains("could not be read"));
            let _ = fs::set_permissions(&thr_path, fs::Permissions::from_mode(0o644));
        }

        let rep_dir = TempDir::new("cov-rep-noreader");
        rep_dir.write(
            BINDING_PATH,
            "## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `r` | `just p` | `out.txt` | `just r1`, `just r2` | `just r1` |\n",
        );
        assert!(
            resolve_report_spec(&ReportOptions {
                root: rep_dir.path().to_path_buf(),
                name: String::from("r"),
                reader: None,
                produce: None,
                path: None,
                reuse_tree: false,
            })
            .is_ok()
        );

        assert!(parse_service_url("http://[::1]:bad/x").is_err());
        assert!(first_resolved_addr(None, "h", 80).is_err());
        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|srv| {
            let port = srv.local_addr().map_or(0, |a| a.port());
            let h = thread::spawn(move || {
                let _ = srv.accept().map(|(mut stream, _)| {
                    let _ = stream.write_all(b"GARBAGE\r\n");
                });
            });
            let res = probe_ready_url(&format!("http://127.0.0.1:{port}/"), Duration::from_secs(1));
            let _ = h.join();
            assert!(res.is_err_and(|e| e.contains("BadStatusLine")));
            true
        }));
        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|srv| {
            let port = srv.local_addr().map_or(0, |a| a.port());
            let h = thread::spawn(move || {
                let _ = srv.accept().map(|(_stream, _)| {
                    thread::sleep(Duration::from_millis(250));
                });
            });
            let res = probe_ready_url(
                &format!("http://127.0.0.1:{port}/"),
                Duration::from_millis(50),
            );
            let _ = h.join();
            assert!(res.is_err());
            true
        }));
        assert!(
            spawn_boot_service(
                "true",
                dir.path(),
                &BTreeMap::new(),
                &dir.path().join("no_dir/boot.log"),
            )
            .is_err()
        );

        let port_in_cmd = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("true"),
            ready: String::from("ftp://127.0.0.1:99/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![String::from("echo"), String::from("{port}")],
        });
        assert_eq!(port_in_cmd.exit_code, 1);
        let port_in_env = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("true"),
            ready: String::from("ftp://127.0.0.1:99/"),
            timeout_secs: 1.0,
            env_pairs: vec![(String::from("P"), String::from("{port}"))],
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(port_in_env.exit_code, 1);
        let port_in_listens = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("true"),
            ready: String::from("ftp://127.0.0.1:99/"),
            timeout_secs: 1.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: vec![String::from("127.0.0.1:{port}")],
            command: Vec::new(),
        });
        assert_eq!(port_in_listens.exit_code, 1);
    }

    #[test]
    fn coverage_ci_stable_implicit_else_branches() {
        let dir = TempDir::new("cov-ci-stable");
        init_git_repo(&dir);
        let _ = fs::remove_file(dir.path().join("README.md"));
        assert_eq!(tree_id(dir.path()).len(), 40);

        dir.write(BINDING_PATH, "## Speed\n- Default branch:   \n");
        assert_ne!(default_branch_candidates(dir.path()).len(), 0);

        assert_eq!(markdown_bullets("- no colon here\n").len(), 0);
        assert_eq!(markdown_ticked("``").len(), 0);

        assert_eq!(shell_split("  a  b\\"), vec!["a", "b"]);
        assert_eq!(
            justfile_echoed_recipe("bar:\n    # comment\n    echo ok\n", "bar"),
            Some(String::from("ok"))
        );
        assert_eq!(
            justfile_echoed_recipe("bar:\n    @printf 'ok'\n", "bar"),
            Some(String::from("ok"))
        );
        assert_eq!(justfile_echoed_recipe("bar:\n    run-tool\n", "bar"), None);
        assert_eq!(
            gate_shard_cap("## Speed\n- Stability shards: 2\n", "test-stability", 4),
            2
        );
        assert_eq!(
            waiting_gates(
                "## Gates\n| Gate | Tool |\n| --- | --- |\n|  | plain |\n| `a` | plain |\n",
                "",
            )
            .len(),
            0
        );

        let all_idle = TempDir::new("cov-all-idle");
        all_idle.write(
            BINDING_PATH,
            "## Gates\n| Gate | Tool |\n| --- | --- |\n| `w` | `later: wait` |\n## Speed\n- Shards: 2\n",
        );
        all_idle.write(
            "justfile",
            "tier1_gates := \"w\"\ntier1_sharded := \"\"\ntier1_jobs := \"w\"\nw:\n    @echo 'later: wait'\n",
        );
        assert!(shape_ci_jobs(all_idle.path(), false).is_ok_and(|s| s.short.is_empty()));

        assert_eq!(
            scoped_seconds_ceilings("[ceilings.seconds]\nbad = \"x\"\nneg = -1\n", false).len(),
            0
        );
        let bad_sec_rec = vec![JsonValue::Object(vec![
            (String::from("key"), JsonValue::Str(String::from("k"))),
            (
                String::from("status"),
                JsonValue::Str(String::from("green")),
            ),
            (String::from("exit"), JsonValue::I64(0)),
            (String::from("seconds"), json_f64(-1.0)),
        ])];
        assert_eq!(qualifying_seconds(&bad_sec_rec, "k").len(), 0);

        let unrelated_tip = format!(
            r#"{{"total_count":1,"workflow_runs":[{{"head_repository":{{"full_name":"o/r"}},"status":"completed","event":"push","conclusion":"success","head_sha":"{}","created_at":"2026-04-15T10:00:00Z"}}]}}"#,
            "0".repeat(40)
        );
        assert_eq!(
            evaluate_on_tip(&unrelated_tip, dir.path(), "HEAD", "o/r", false),
            "none"
        );

        let weird_yaml = "\
jobs:
  - not_a_job
    orphan_indented: 1
  a:
    needs:
      - \"\"
      - b
on:
  push:
";
        let weird_dag = parse_workflow_needs(weird_yaml);
        assert_eq!(weird_dag.get("a").map(Vec::len), Some(1));

        append_kv_output(Some(Path::new("")), "k", "v");

        let repo_ord = TempDir::new("cov-sel-ord");
        init_git_repo(&repo_ord);
        git_ok(repo_ord.path(), &["checkout", "-b", "feat/ord"]);
        repo_ord.write("o.txt", "1\n");
        git_ok(repo_ord.path(), &["add", "."]);
        git_ok(repo_ord.path(), &["commit", "-m", "ord"]);
        let ord_sha = git_ok(repo_ord.path(), &["rev-parse", "HEAD"]);
        git_ok(repo_ord.path(), &["checkout", "main"]);
        git_ok(
            repo_ord.path(),
            &["merge", "--no-ff", "feat/ord", "-m", "merge ord"],
        );
        let newer_first = format!(
            r#"{{"workflow_runs":[
                {{"id":20,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{ord_sha}","created_at":"2026-04-15T10:05:00Z"}},
                {{"id":19,"repository":{{"full_name":"o/r"}},"path":".github/workflows/ci.yml","event":"pull_request","status":"completed","conclusion":"success","head_sha":"{ord_sha}","created_at":"2026-04-15T10:00:00Z"}}
            ]}}"#
        );
        let sel_ord = select_already_proven(
            &AlreadyProvenSelectOptions {
                root: repo_ord.path().to_path_buf(),
                repository: String::from("o/r"),
                base_branch: String::from("main"),
                attempt: String::from("1"),
                max_age: 3600.0,
                now: Some(String::from("2026-04-15T10:10:00Z")),
                head: None,
                output: None,
            },
            Some(&newer_first),
        );
        assert!(sel_ord.contains("candidate 20"));

        repo_ord.write("t_mixed/ignore.txt", "hi");
        repo_ord.write(
            "t_mixed/a.jsonl",
            "{\"key\":\"tier0\",\"seconds\":0.5,\"status\":\"green\",\"exit\":0,\"run\":\"20\"}\n{\"kind\":\"tier\",\"gates\":[123,\"lint\"],\"run\":\"20\"}\n",
        );
        assert!(
            validate_timings_for_proven(
                &repo_ord.path().join("t_mixed"),
                "",
                &BTreeSet::new(),
                "20"
            )
            .is_ok()
        );

        let rep_non_judge = TempDir::new("cov-rep-nonjudge");
        rep_non_judge.write(
            BINDING_PATH,
            "## Shared reports\n| Report | Producer | Paths | Readers | Judged by |\n| --- | --- | --- | --- | --- |\n| `r` | `just __ratchet_no_such_recipe__` | `out.txt` | `just r1`, `just r2` | `just r1` |\n",
        );
        let non_judge_fail = run_shared_report_with(
            &ReportOptions {
                root: rep_non_judge.path().to_path_buf(),
                name: String::from("r"),
                reader: Some(String::from("r2")),
                produce: None,
                path: None,
                reuse_tree: false,
            },
            Duration::from_secs(5),
            "",
            false,
            Some("   "),
        );
        assert_eq!(non_judge_fail.exit_code, 1);

        let mixed_files = TempDir::new("cov-collect-files");
        mixed_files.write("sub/other.txt", "ignore");
        mixed_files.write("sub/timing.jsonl", "{}\n");
        let mut found_files = Vec::new();
        collect_files_named(mixed_files.path(), "timing.jsonl", &mut found_files);
        assert_eq!(found_files.len(), 1);
        assert_eq!(
            measure_cache_paths(
                mixed_files.path(),
                &[String::from("sub/*.txt"), String::from("sub/other.txt")],
            ),
            6
        );
        let mut budget_out = Vec::new();
        assert!(
            run_budget(
                &BudgetOptions {
                    root: mixed_files.path().to_path_buf(),
                    key: String::from("k"),
                    file: PathBuf::from(THRESHOLDS_PATH),
                    tier: None,
                    over: OverPolicy::Report,
                    report: None,
                    set_headroom: None,
                    work: Vec::new(),
                    command: Some(vec![String::from("__ratchet_nonexistent_budget_bin__")]),
                },
                &mut budget_out,
            )
            .is_err()
        );
    }

    #[test]
    fn with_service_retries_dynamic_port_when_busy_in_toctou_window() {
        let dir = TempDir::new("port-toctou");
        let opts = WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: String::from("echo {port}"),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 2.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        };
        let mut calls = 0usize;
        let retried = prepare_unoccupied_plan(&opts, true, None, "127.0.0.1:0", |_| {
            calls += 1;
            calls < 2
        });
        assert!(retried.is_ok());
        assert_eq!(calls, 2);

        let exhausted = prepare_unoccupied_plan(&opts, true, None, "127.0.0.1:0", |_| true);
        assert!(
            exhausted
                .err()
                .is_some_and(|e| e.contains("already answers before the boot"))
        );
    }

    #[test]
    fn with_service_graceful_and_listens_work() {
        let dir = TempDir::new("graceful-listens");
        assert!(validate_listen_spec("127.0.0.1").is_ok());
        assert!(validate_listen_spec("0.0.0.0").is_ok());
        assert!(validate_listen_spec("::").is_ok());
        assert!(validate_listen_spec("127.0.0.1:{port}").is_ok());
        assert!(validate_listen_spec("not-an-ip").is_err());
        assert_eq!(
            parse_listen_target("::", 8080),
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8080))
        );
        assert_eq!(
            parse_listen_target("0.0.0.0", 8080),
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        );
        assert!(parse_listen_target("bad-addr", 8080).is_err());

        // Service that handles SIGTERM cleanly with exit 0
        let clean_srv = dir.write(
            "clean_srv.py",
            "\
import http.server, signal, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers(); self.wfile.write(b'ok')
    def log_message(self, *a): pass
s = http.server.HTTPServer(('127.0.0.1', port), H)
def stop(*a): sys.exit(0)
signal.signal(signal.SIGTERM, stop)
s.serve_forever()
",
        );
        let ok = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}}", clean_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(3.0),
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: vec![
                String::from("127.0.0.1"),
                String::from("0.0.0.0"),
                String::from("127.0.0.1:{port}"),
            ],
            command: vec![String::from("true")],
        });
        assert_eq!(ok.exit_code, 0, "{:?}", ok.problems);

        // Unreachable listen target fails
        let bad_listen = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}}", clean_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: None,
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: vec![String::from("127.0.0.1:1"), String::from("bad-spec")],
            command: Vec::new(),
        });
        assert_eq!(bad_listen.exit_code, 1);
        assert!(
            bad_listen
                .problems
                .iter()
                .any(|p| p.contains("did not accept"))
        );
        assert!(
            bad_listen
                .problems
                .iter()
                .any(|p| p.contains("invalid --listens"))
        );

        // Service that exits non-zero on SIGTERM fails graceful
        let nonzero_srv = dir.write(
            "nonzero_srv.py",
            "\
import http.server, signal, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers()
    def log_message(self, *a): pass
s = http.server.HTTPServer(('127.0.0.1', port), H)
def stop(*a): sys.exit(7)
signal.signal(signal.SIGTERM, stop)
s.serve_forever()
",
        );
        let nz = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}}", nonzero_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(3.0),
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(nz.exit_code, 1);
        assert!(
            nz.problems
                .iter()
                .any(|p| p.contains("exited with code 7 (not 0) after SIGTERM"))
        );

        // Service that ignores SIGTERM times out on graceful
        let hang_srv = dir.write(
            "hang_srv.py",
            "\
import http.server, signal, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers()
    def log_message(self, *a): pass
signal.signal(signal.SIGTERM, signal.SIG_IGN)
http.server.HTTPServer(('127.0.0.1', port), H).serve_forever()
",
        );
        let hung = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}}", hang_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(0.15),
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: Vec::new(),
        });
        assert_eq!(hung.exit_code, 1);
        assert!(hung.problems.iter().any(|p| p.contains("still running")));

        // Service that exits during probe command before SIGTERM
        let short_srv = dir.write(
            "short_srv.py",
            "\
import http.server, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers()
    def log_message(self, *a): pass
http.server.HTTPServer(('127.0.0.1', port), H).handle_request()
import os; os._exit(0)
",
        );
        let early = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}}", short_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(1.0),
            signal_after_secs: DEFAULT_SIGNAL_AFTER_SECS,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![String::from("sleep"), String::from("0.1")],
        });
        assert_eq!(early.exit_code, 1);
        assert!(
            early
                .problems
                .iter()
                .any(|p| p.contains("before it was signalled"))
        );
    }

    #[test]
    fn with_service_graceful_held_request_protocol() {
        let dir = TempDir::new("graceful-held");
        let short_srv = dir.write(
            "short_srv.py",
            "\
import http.server, sys
port = int(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers()
    def log_message(self, *a): pass
http.server.HTTPServer(('127.0.0.1', port), H).handle_request()
import os; os._exit(0)
",
        );

        // Full graceful-stop protocol with held body request across SIGTERM
        let drain_srv = dir.write(
            "drain_srv.py",
            "\
import http.server, signal, socketserver, sys, threading
port = int(sys.argv[1])
mode = sys.argv[2]
class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = False
    allow_reuse_address = True
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.send_header('Content-Length', '2'); self.end_headers(); self.wfile.write(b'ok')
    def do_POST(self):
        n = int(self.headers.get('Content-Length', '0'))
        self.rfile.read(n)
        if mode == 'drop':
            self.close_connection = True
            return
        code = 500 if mode == 'wrong' else 422
        self.send_response(code); self.send_header('Content-Length', '2'); self.end_headers(); self.wfile.write(b'{}')
    def log_message(self, *a): pass
s = S(('127.0.0.1', port), H)
def stop(*a):
    if mode == 'drop':
        import os; os._exit(0)
    if mode == 'exit7':
        import os; os._exit(7)
    threading.Thread(target=s.shutdown, daemon=True).start()
signal.signal(signal.SIGTERM, stop)
s.serve_forever(poll_interval=0.05)
",
        );
        let sender_py = dir.write(
            "sender.py",
            "\
import os, pathlib, sys, time
sending = pathlib.Path(os.environ['RATCHET_SENDING'])
stopping = pathlib.Path(os.environ['RATCHET_STOPPING'])
holding = pathlib.Path(str(sending) + '.holding')
pending = pathlib.Path(str(sending) + '.pending')
pending.write_text(sys.argv[1] + '\\n')
pending.replace(sending)
deadline = time.monotonic() + 5
while not holding.exists() and not stopping.exists() and time.monotonic() < deadline:
    time.sleep(0.01)
if sys.argv[2] == 'wait':
    while not stopping.exists() and time.monotonic() < deadline:
        time.sleep(0.01)
",
        );
        let held_ok = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} ok", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(3.0),
            signal_after_secs: 0.15,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("python3"),
                sender_py.to_string_lossy().into_owned(),
                String::from("POST http://127.0.0.1:{port}/api 422 {}"),
                String::from("wait"),
            ],
        });
        assert_eq!(held_ok.exit_code, 0, "{:?}", held_ok.problems);

        // Held request dropped on abrupt SIGTERM exit -> red
        let held_drop = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} drop", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(3.0),
            signal_after_secs: 0.15,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("python3"),
                sender_py.to_string_lossy().into_owned(),
                String::from("POST http://127.0.0.1:{port}/api 422 {}"),
                String::from("wait"),
            ],
        });
        assert_eq!(held_drop.exit_code, 1);
        assert!(held_drop.problems.iter().any(|p| p.contains("was dropped")));

        // Held request answered with wrong status -> red
        let held_wrong = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} wrong", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(3.0),
            signal_after_secs: 0.15,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("python3"),
                sender_py.to_string_lossy().into_owned(),
                String::from("POST http://127.0.0.1:{port}/api 422 {}"),
                String::from("wait"),
            ],
        });
        assert_eq!(held_wrong.exit_code, 1);
        assert!(held_wrong.problems.iter().any(|p| p.contains("HTTP 500")));

        // No body route + sender exits before signal-after -> fallback path succeeds
        let no_body_ok = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} ok", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(3.0),
            signal_after_secs: 0.5,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("python3"),
                sender_py.to_string_lossy().into_owned(),
                String::from("GET http://127.0.0.1:{port}/health 200"),
                String::from("exit"),
            ],
        });
        assert_eq!(no_body_ok.exit_code, 0, "{:?}", no_body_ok.problems);

        // Command never creates RATCHET_SENDING within timeout -> red
        let no_send = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} ok", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 1.5,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(2.0),
            signal_after_secs: 0.05,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![String::from("sleep"), String::from("5")],
        });
        assert_eq!(no_send.exit_code, 1, "{:?}", no_send.problems);
        assert!(
            no_send
                .problems
                .iter()
                .any(|p| p.contains("did not start sending")),
            "{:?}",
            no_send.problems
        );

        // Command cannot be spawned under --graceful -> 127
        let bad_cmd = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} ok", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(2.0),
            signal_after_secs: 0.05,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![String::from("/nonexistent-ratchet-graceful-cmd")],
        });
        assert_eq!(bad_cmd.exit_code, 127);

        // Service dies before SIGTERM after sending -> red
        let died_after_send = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}}", short_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(2.0),
            signal_after_secs: 0.15,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("python3"),
                sender_py.to_string_lossy().into_owned(),
                String::from("GET http://127.0.0.1:{port}/health 200"),
                String::from("wait"),
            ],
        });
        assert_eq!(
            died_after_send.exit_code, 1,
            "{:?}",
            died_after_send.problems
        );
        assert!(
            died_after_send
                .problems
                .iter()
                .any(|p| p.contains("before it was signalled")),
            "{:?}",
            died_after_send.problems
        );

        // Service exits non-zero after SIGTERM on sending path -> red
        let nz_after_send = run_with_service(&WithServiceOptions {
            root: dir.path().to_path_buf(),
            boot: format!("exec python3 {} {{port}} exit7", drain_srv.display()),
            ready: String::from("http://127.0.0.1:{port}/health"),
            timeout_secs: 5.0,
            env_pairs: Vec::new(),
            refuses: Vec::new(),
            graceful_secs: Some(2.0),
            signal_after_secs: 0.15,
            loopback_only: false,
            listens: Vec::new(),
            command: vec![
                String::from("python3"),
                sender_py.to_string_lossy().into_owned(),
                String::from("GET http://127.0.0.1:{port}/health 200"),
                String::from("wait"),
            ],
        });
        assert_eq!(nz_after_send.exit_code, 1);
        assert!(
            nz_after_send
                .problems
                .iter()
                .any(|p| p.contains("exited with code 7"))
        );
    }

    #[test]
    fn run_ci_job_alone_writes_stamped_timing_report() {
        let dir = TempDir::new("alone-report");
        dir.write(
            "justfile",
            "tier1_gates := \"g1\"\ntier1_sharded := \"\"\ntier1_jobs := \"g1\"\n",
        );
        let rep_rel = PathBuf::from("alone-timing.jsonl");
        let ok_res = run_ci_job(&CiRunJobOptions {
            root: dir.path().to_path_buf(),
            name: String::from("g1"),
            deep: false,
            runner: String::from("sh -c 'echo ok' --"),
            jobs: None,
            report: Some(rep_rel.clone()),
        });
        assert!(ok_res.is_ok_and(|o| o.exit_code == 0));

        let fail_res = run_ci_job(&CiRunJobOptions {
            root: dir.path().to_path_buf(),
            name: String::from("g1"),
            deep: false,
            runner: String::from("sh -c 'exit 4' --"),
            jobs: None,
            report: Some(rep_rel.clone()),
        });
        assert!(fail_res.is_ok_and(|o| o.exit_code == 4));

        let raw = fs::read_to_string(dir.path().join(&rep_rel)).unwrap_or_default();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 2);
        let first = parse_json(lines[0]).ok();
        assert_eq!(
            first
                .as_ref()
                .and_then(|v| v.get("key"))
                .and_then(JsonValue::as_str),
            Some("g1")
        );
        assert_eq!(
            first
                .as_ref()
                .and_then(|v| v.get("exit"))
                .and_then(JsonValue::as_i64),
            Some(0)
        );
        assert_eq!(
            first
                .as_ref()
                .and_then(|v| v.get("status"))
                .and_then(JsonValue::as_str),
            Some("green")
        );
        assert!(
            first
                .as_ref()
                .and_then(|v| v.get("at"))
                .and_then(JsonValue::as_str)
                .is_some_and(|s| !s.is_empty())
        );
        let second = parse_json(lines[1]).ok();
        assert_eq!(
            second
                .as_ref()
                .and_then(|v| v.get("exit"))
                .and_then(JsonValue::as_i64),
            Some(4)
        );
        assert_eq!(
            second
                .as_ref()
                .and_then(|v| v.get("status"))
                .and_then(JsonValue::as_str),
            Some("failed")
        );
    }

    #[test]
    fn file_lock_reclaims_stale_locks_and_respects_live_and_grace() {
        let dir = TempDir::new("lock-reclaim");
        let my_pid = std::process::id();
        assert!(pid_is_alive(my_pid));
        assert!(!pid_is_alive(0));

        let mut child = Command::new("true").spawn().ok();
        let dead_pid = child.as_mut().map_or(0, |c| {
            let id = c.id();
            let _ = c.wait();
            id
        });
        assert!(!pid_is_alive(dead_pid));

        let dead_lock = dir.write("dead.lock", &format!("{dead_pid}\n"));
        assert_eq!(
            classify_existing_lock(&dead_lock, SystemTime::now(), Duration::from_secs(2)),
            ExistingLockState::StaleDeadPid
        );
        let acquired = FileLockGuard::acquire(dead_lock.clone(), Duration::from_millis(200));
        assert!(acquired.is_ok());
        assert_eq!(
            fs::read_to_string(&dead_lock).unwrap_or_default().trim(),
            my_pid.to_string()
        );
        drop(acquired);
        assert!(!dead_lock.exists());

        let legacy_empty = dir.write("legacy.lock", "");
        let future = SystemTime::now() + Duration::from_secs(5);
        assert_eq!(
            classify_existing_lock(&legacy_empty, future, Duration::from_secs(2)),
            ExistingLockState::StaleEmpty
        );
        let reclaimed = FileLockGuard::acquire_with_stale_grace(
            legacy_empty.clone(),
            Duration::from_millis(200),
            Duration::ZERO,
        );
        assert!(reclaimed.is_ok());
        assert_eq!(
            fs::read_to_string(&legacy_empty).unwrap_or_default().trim(),
            my_pid.to_string()
        );
        drop(reclaimed);

        let fresh_empty = dir.write("fresh.lock", "");
        assert_eq!(
            classify_existing_lock(&fresh_empty, SystemTime::now(), Duration::from_secs(60)),
            ExistingLockState::Live
        );
        assert!(
            FileLockGuard::acquire_with_stale_grace(
                fresh_empty,
                Duration::from_millis(40),
                Duration::from_secs(60),
            )
            .is_err()
        );

        let live_lock = dir.write("live.lock", &format!("{my_pid}\n"));
        assert_eq!(
            classify_existing_lock(&live_lock, SystemTime::now(), Duration::ZERO),
            ExistingLockState::Live
        );
        assert!(!try_reclaim_stale_lock(&live_lock, Duration::ZERO));
        assert!(live_lock.exists());
        assert!(
            FileLockGuard::acquire_with_stale_grace(
                live_lock,
                Duration::from_millis(40),
                Duration::ZERO,
            )
            .is_err()
        );

        let garbage = dir.write("garbage.lock", "not-a-pid\n");
        assert_eq!(
            classify_existing_lock(&garbage, SystemTime::now(), Duration::ZERO),
            ExistingLockState::Live
        );
        assert_eq!(
            classify_existing_lock(
                &dir.path().join("missing.lock"),
                SystemTime::now(),
                Duration::ZERO
            ),
            ExistingLockState::Live
        );
        assert_eq!(
            classify_existing_lock(dir.path(), SystemTime::now(), Duration::ZERO),
            ExistingLockState::Live
        );

        let contended = dir.write("contended.lock", "0\n");
        let reclaim_file = sibling_lock_path(&contended, ".reclaim");
        let _ = fs::write(&reclaim_file, "");
        assert!(!try_reclaim_stale_lock(&contended, Duration::from_secs(60)));
        assert!(contended.exists());
        assert!(try_reclaim_stale_lock(&contended, Duration::ZERO));
        assert!(!contended.exists());
        assert!(!reclaim_file.exists());
    }

    #[test]
    fn with_service_loopback_only_proc_parsers_and_judgement() {
        assert_eq!(
            decode_proc_hex_addr("0100007F:1F90"),
            Some((IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        );
        assert_eq!(
            decode_proc_hex_addr("00000000:1F91"),
            Some((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8081))
        );
        assert_eq!(
            decode_proc_hex_addr("00000000000000000000000001000000:1F92"),
            Some((IpAddr::V6(Ipv6Addr::LOCALHOST), 8082))
        );
        assert_eq!(
            decode_proc_hex_addr("00000000000000000000000000000000:1F93"),
            Some((IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8083))
        );
        assert_eq!(
            decode_proc_hex_addr("0000000000000000FFFF00000100007F:1F94"),
            Some((IpAddr::V4(Ipv4Addr::LOCALHOST), 8084))
        );
        assert_eq!(decode_proc_hex_addr("ABC:1F90"), None);
        assert_eq!(decode_proc_hex_addr("ZZZZZZZZ:1F90"), None);
        assert_eq!(decode_proc_hex_addr("0102030405:1F90"), None);
        assert_eq!(decode_proc_hex_addr("no-colon"), None);

        let tcp_table = concat!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
            "   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345\n",
            "   1: 00000000:1F91 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 67890\n",
            "   2: 0A000001:1F95 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 22222\n",
            "   3: 0100007F:1F92 00000000:0000 01 00000000:00000000 00:00000000 00000000  1000        0 99999\n",
            "   short line\n",
            "   4: BADADDR:1F93 00000000:0000 0A 0 0 0 0 0 0 11111\n",
        );
        let listeners = parse_proc_tcp_listeners(tcp_table);
        assert_eq!(listeners.len(), 3);
        assert_eq!(
            listeners.get("socket:[12345]"),
            Some(&(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080))
        );
        assert_eq!(
            listeners.get("socket:[67890]"),
            Some(&(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8081))
        );

        assert_eq!(
            parse_proc_stat_entry("100 (my (proc)) S 1 100 100"),
            Some((1, 100))
        );
        assert_eq!(parse_proc_stat_entry("100 (z) Z 1 100 100"), None);
        assert_eq!(parse_proc_stat_entry("bad"), None);

        let fake_proc = TempDir::new("fake-proc");
        assert!(collect_service_sockets_at(&fake_proc.path().join("missing"), 100).is_empty());
        fake_proc.write("non-pid/stat", "x");
        fake_proc.write("100/stat", "100 (srv) S 1 100 100\n");
        fake_proc.write("101/stat", "101 (child) S 100 200 100\n");
        fake_proc.write("102/stat", "102 (pgrp) S 1 100 100\n");
        fake_proc.write("103/stat", "103 (z) Z 1 100 100\n");
        fake_proc.write("200/stat", "200 (other) S 1 200 200\n");
        fake_proc.write("100/net/tcp", tcp_table);
        let fd_dir = fake_proc.path().join("101/fd");
        let _ = fs::create_dir_all(&fd_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let _ = symlink("socket:[12345]", fd_dir.join("3"));
            let _ = symlink("socket:[67890]", fd_dir.join("4"));
            let _ = symlink("/dev/null", fd_dir.join("5"));
        }
        let sockets = collect_service_sockets_at(fake_proc.path(), 100);
        #[cfg(unix)]
        {
            assert!(sockets.contains("socket:[12345]"));
            assert!(sockets.contains("socket:[67890]"));
        }
        let table = read_proc_tcp_table_at(fake_proc.path(), 100);
        assert_eq!(table.len(), 3);

        let mut bad_only = BTreeSet::new();
        bad_only.insert(String::from("socket:[67890]"));
        bad_only.insert(String::from("socket:[22222]"));
        let errs = judge_loopback_listeners(&table, &bad_only, 8080, &[]);
        assert_eq!(errs.len(), 2);
        assert!(errs.iter().any(|e| e.contains("every interface")));
        assert!(errs.iter().any(|e| e.contains("not a loopback address")));

        let allowed = judge_loopback_listeners(
            &table,
            &bad_only,
            8081,
            &[String::from("0.0.0.0:8081"), String::from("1.0.0.10")],
        );
        assert!(allowed.is_empty(), "{allowed:?}");

        let fallback_errs = judge_loopback_listeners(&table, &BTreeSet::new(), 8081, &[]);
        assert_eq!(fallback_errs.len(), 1);

        assert_eq!(
            check_loopback_only(std::process::id(), "http://127.0.0.1:1/", &[], false),
            Vec::<String>::new()
        );
        let _ = check_loopback_only(std::process::id(), "http://127.0.0.1:1/", &[], true);
        assert_eq!(DEFAULT_REPORT_LOCK_TIMEOUT_SECS, 900);
    }

    #[test]
    fn stacked_base_min_mutants_clamping_and_scoped_report_tree_id_work() {
        assert_eq!(clamp_shards_by_min_mutants(128, 0, 8), 1);
        assert_eq!(clamp_shards_by_min_mutants(128, 9, 8), 2);
        assert_eq!(clamp_shards_by_min_mutants(4, 100, 8), 4);
        assert!(!path_matches_scope_entry("src/lib.rs", "   "));

        let dir = TempDir::new("stacked-and-scoped");
        let main_sha = init_git_repo(&dir);
        dir.write(
            BINDING_PATH,
            "\
# Binding

## Shared reports
| Report | Producer | Paths | Readers | Judged by |
| --- | --- | --- | --- | --- |
| `suite` | `just suite-report` | `coverage/lcov.info` | `just test`, `just coverage` | `just test` |

## Speed
- Shards: 4
- Mutation shards: 128
",
        );
        dir.write(THRESHOLDS_PATH, "[mutation]\nmin_mutants_per_shard = 8\n");
        dir.write(
            "justfile",
            "tier1_gates := \"test mutation-changed\"\ntier1_sharded := \"mutation-changed\"\ntier1_jobs := \"test mutation-changed\"\n",
        );
        dir.write(
            "crates/a/src/lib.rs",
            "pub fn a(x: i32) -> i32 {\n    x + 1\n}\n",
        );
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "feat: binding"]);

        git_ok(dir.path(), &["checkout", "-b", "feat-1"]);
        dir.write(
            "crates/a/src/lib.rs",
            "pub fn a(x: i32) -> i32 {\n    if x == 0 {\n        return 1;\n    }\n    x + 2\n}\n",
        );
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "feat: parent"]);
        let feat1_sha = git_ok(dir.path(), &["rev-parse", "HEAD"]);

        git_ok(dir.path(), &["checkout", "-b", "feat-2"]);
        dir.write(
            "crates/b/src/lib.rs",
            "// comment\nuse std::fmt;\npub fn b(y: i32) -> bool {\n    y >= 10 && y != 20\n}\n",
        );
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "feat: child"]);

        assert_eq!(
            base_commit_with_env(dir.path(), Some("feat-1"), None, None).as_deref(),
            Some(feat1_sha.as_str())
        );
        assert_eq!(
            base_commit_with_env(
                dir.path(),
                None,
                Some("pull_request"),
                Some("refs/heads/feat-1"),
            )
            .as_deref(),
            Some(feat1_sha.as_str())
        );
        assert_ne!(feat1_sha, main_sha);

        let out_file = dir.path().join("stacked_base.txt");
        let chg = run_changed_with_base(
            &ChangedOptions {
                root: dir.path().to_path_buf(),
                command: vec![
                    String::from("sh"),
                    String::from("-c"),
                    format!("printf '%s' \"$1\" > '{}'", out_file.display()),
                    String::from("_"),
                    String::from("{base}"),
                ],
            },
            Some("feat-1"),
        );
        assert_eq!(chg.exit_code, 0);
        assert_eq!(fs::read_to_string(&out_file).unwrap_or_default(), feat1_sha);
        let _ = fs::remove_file(&out_file);

        let shape = shape_ci_jobs(dir.path(), false);
        assert!(shape.is_ok_and(|s| {
            let mut_shards: Vec<_> = s
                .matrix
                .iter()
                .filter(|e| e.gate == "mutation-changed")
                .collect();
            assert_eq!(mut_shards.len(), 2, "expected 128 shards clamped to 2");
            true
        }));

        let scoped_binding = "\
# Binding

## Shared reports
- Inputs (suite): `crates/**`, `Cargo.toml`

| Report | Producer | Paths | Readers | Judged by |
| --- | --- | --- | --- | --- |
| `suite` | `just suite-report` | `coverage/lcov.info` | `just test`, `just coverage` | `just test` |
";
        let parsed_scoped = parse_shared_reports(Some(scoped_binding));
        assert!(parsed_scoped.is_ok_and(|specs| {
            assert_eq!(
                specs[0].inputs,
                vec![String::from("crates/**"), String::from("Cargo.toml")]
            );
            true
        }));

        dir.write(
            BINDING_PATH,
            "## Speed\n- Shards: 4\n- Mutation shards: 128\n- Min mutants per shard: 2\n",
        );
        assert_eq!(
            read_min_mutants_per_shard(dir.path(), "## Speed\n- Min mutants per shard: 2\n",),
            2
        );
        assert_eq!(
            read_min_mutants_per_shard(Path::new("/nonexistent"), ""),
            DEFAULT_MIN_MUTANTS_PER_SHARD
        );

        let _ = fs::remove_file(dir.path().join("justfile"));
        dir.write(
            CONFIG_FILENAME,
            "[project]\nname = \"d\"\nschema_version = 1\n\
             [[gate]]\nname = \"mutation-changed\"\ntier = \"1\"\ncommand = \"true\"\nshards = 64\n",
        );
        assert!(shape_ci_jobs(dir.path(), false).is_ok_and(|s| s.matrix.len() == 6));

        let t_base = tree_id_scoped(
            dir.path(),
            &[String::from("crates/**")],
            &[String::from("coverage/lcov.info")],
            true,
        );
        dir.write("unrelated_scratch.txt", "ignored\n");
        dir.write("coverage/lcov.info", "TN:\n");
        let t_untracked = tree_id_scoped(
            dir.path(),
            &[String::from("crates/**")],
            &[String::from("coverage/lcov.info")],
            true,
        );
        assert_eq!(t_base, t_untracked);
        let t_skip_untracked =
            tree_id_scoped(dir.path(), &[], &[String::from("coverage/lcov.info")], true);
        dir.write("another_untracked.md", "also ignored\n");
        assert_eq!(
            t_skip_untracked,
            tree_id_scoped(dir.path(), &[], &[String::from("coverage/lcov.info")], true,)
        );
        dir.write("crates/b/src/extra.rs", "pub const E: u8 = 1;\n");
        let t_in_scope = tree_id_scoped(
            dir.path(),
            &[String::from("crates/**")],
            &[String::from("coverage/lcov.info")],
            true,
        );
        assert_ne!(t_base, t_in_scope);
    }

    #[test]
    fn thresholds_min_mutants_and_table_inputs_column_covered() {
        assert_eq!(porcelain_rel_path("R  old.rs -> new.rs"), "new.rs");
        let dir = TempDir::new("r3-thresholds-and-col");
        dir.write(THRESHOLDS_PATH, "[mutation]\nmin_mutants_per_shard = 5\n");
        assert_eq!(read_min_mutants_per_shard(dir.path(), ""), 5);
        dir.write(THRESHOLDS_PATH, "[ceilings]\nmin_mutants_per_shard = 6\n");
        assert_eq!(read_min_mutants_per_shard(dir.path(), ""), 6);
        dir.write(THRESHOLDS_PATH, "[other]\nvalue = 1\n");
        assert_eq!(
            base_commit_with_env(dir.path(), Some("origin/main"), None, None),
            base_commit_with_env(dir.path(), None, Some("pull_request"), Some("main"))
        );
        assert_eq!(
            base_commit_with_env(dir.path(), Some("origin/main"), None, None),
            base_commit_with_env(dir.path(), None, Some("pull_request"), Some("origin/main"))
        );
        assert_eq!(
            base_commit_with_env(dir.path(), None, None, None),
            base_commit_with_env(dir.path(), None, Some("push"), Some("main"))
        );
        assert_eq!(
            read_min_mutants_per_shard(dir.path(), ""),
            DEFAULT_MIN_MUTANTS_PER_SHARD
        );

        let col_binding = "\
# Binding

## Shared reports

| Report | Producer | Paths | Readers | Judged by | Inputs |
| --- | --- | --- | --- | --- | --- |
| `suite` | `just suite-report` | `coverage/lcov.info` | `just test`, `just coverage` | `just test` | `src/**` |
";
        let specs = parse_shared_reports(Some(col_binding)).unwrap_or_default();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].inputs, vec![String::from("src/**")]);

        dir.write("docs/process/binding.md", col_binding);
        dir.write("src/lib.rs", "pub fn x() {}\n");
        let rep = run_shared_report_scoped(
            &ReportOptions {
                root: dir.path().to_path_buf(),
                name: String::from("suite"),
                reader: None,
                produce: Some(String::from(
                    "mkdir -p coverage && printf 'TN:\\n' > coverage/lcov.info",
                )),
                path: Some(String::from("coverage/lcov.info")),
                reuse_tree: false,
            },
            &[String::from("src/**")],
        );
        assert_eq!(rep.exit_code, 0);
    }
}
