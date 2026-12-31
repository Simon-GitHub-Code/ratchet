use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::{CONFIG_FILENAME, RatchetConfig, glob_matches};
use crate::crypto::sha256_hex;
use crate::json::{JsonValue, escape_json_string, parse_json};
use crate::telemetry::measure_child_cpu;
use crate::toml::{TomlValue, format_toml_key, parse_toml};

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
    let spec = format!("{base}:{BINDING_PATH}");
    run_git(root, &["show", &spec]).is_none()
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiJob {
    pub name: String,
    pub gates: Vec<String>,
}

impl CiJob {
    #[must_use]
    pub fn alone(&self) -> bool {
        self.gates.len() == 1 && self.gates[0] == self.name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiJobLists {
    pub gates: Vec<String>,
    pub sharded: BTreeSet<String>,
    pub words: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiLongEntry {
    pub gate: String,
    pub shard: usize,
    pub shards: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiShape {
    pub count: usize,
    pub tier: String,
    pub short: Vec<String>,
    pub long: Vec<String>,
    pub matrix: Vec<CiLongEntry>,
    pub notices: Vec<String>,
}

impl CiShape {
    #[must_use]
    pub fn to_github_output(&self) -> String {
        let list_json =
            JsonValue::Array((1..=self.count).map(|n| JsonValue::U64(n as u64)).collect())
                .to_json();
        let short_json = JsonValue::Array(
            self.short
                .iter()
                .map(|s| JsonValue::Str(s.clone()))
                .collect(),
        )
        .to_json();
        let long_json = JsonValue::Array(
            self.long
                .iter()
                .map(|s| JsonValue::Str(s.clone()))
                .collect(),
        )
        .to_json();
        let matrix_json = JsonValue::Array(
            self.matrix
                .iter()
                .map(|entry| {
                    JsonValue::Object(vec![
                        (String::from("gate"), JsonValue::Str(entry.gate.clone())),
                        (String::from("shard"), JsonValue::U64(entry.shard as u64)),
                        (String::from("shards"), JsonValue::U64(entry.shards as u64)),
                    ])
                })
                .collect(),
        )
        .to_json();
        format!(
            "count={}\nlist={list_json}\n{}={short_json}\n{}_long={long_json}\n{}_long_matrix={matrix_json}\n",
            self.count, self.tier, self.tier, self.tier
        )
    }
}

#[must_use]
pub fn justfile_defines_var(justfile: &str, name: &str) -> bool {
    justfile.lines().any(|line| {
        let trimmed = line.trim_start();
        let rest = trimmed.strip_prefix("export").map_or(trimmed, |after| {
            if after.starts_with([' ', '\t']) {
                after.trim_start()
            } else {
                trimmed
            }
        });
        let Some(after_name) = rest.strip_prefix(name) else {
            return false;
        };
        after_name.trim_start().starts_with(":=")
    })
}

#[must_use]
pub fn justfile_plain_var(justfile: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = justfile.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let rest = trimmed.strip_prefix("export").map_or(trimmed, |after| {
            if after.starts_with([' ', '\t']) {
                after.trim_start()
            } else {
                trimmed
            }
        });
        if let Some(after_name) = rest.strip_prefix(name)
            && let Some(rhs) = after_name.trim_start().strip_prefix(":=")
        {
            let rhs = rhs.trim_start();
            let quote = rhs.chars().next()?;
            if quote != '"' && quote != '\'' {
                return None;
            }
            let after_open = &rhs[1..];
            if let Some(val) = parse_quoted_just_value(after_open, quote, &lines[i + 1..]) {
                return Some(val);
            }
            return None;
        }
        i += 1;
    }
    None
}

fn parse_quoted_just_value(first_rest: &str, quote: char, following: &[&str]) -> Option<String> {
    let mut buf = String::new();
    let mut current = first_rest;
    let mut next_idx = 0;
    loop {
        let mut escaped = false;
        for (idx, ch) in current.char_indices() {
            if escaped {
                buf.push(ch);
                escaped = false;
                continue;
            }
            if quote == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote {
                let tail = current[idx + 1..].trim();
                if tail.is_empty() || tail.starts_with('#') {
                    return Some(buf);
                }
                return None;
            }
            buf.push(ch);
        }
        if next_idx >= following.len() {
            return None;
        }
        buf.push('\n');
        current = following[next_idx];
        next_idx += 1;
    }
}

#[must_use]
pub fn justfile_ordered(justfile: &str, name: &str) -> Option<Vec<String>> {
    let raw = justfile_plain_var(justfile, name)?;
    Some(raw.split_whitespace().map(str::to_owned).collect())
}

#[must_use]
fn justfile_echoed_recipe(justfile: &str, recipe: &str) -> Option<String> {
    let lines: Vec<&str> = justfile.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let stripped = line.strip_prefix('@').unwrap_or(line);
        let Some(after) = stripped.strip_prefix(recipe) else {
            continue;
        };
        let is_header = after.starts_with(':') && !after.starts_with(":=")
            || (after.starts_with([' ', '\t']) && after.contains(':') && !after.contains(":="));
        if !is_header {
            continue;
        }
        let mut body = Vec::new();
        for follow in &lines[idx + 1..] {
            if follow.starts_with([' ', '\t']) {
                let t = follow.trim();
                if !t.is_empty() && !t.starts_with('#') {
                    body.push(t);
                }
            } else if !follow.trim().is_empty() {
                break;
            }
        }
        if body.len() != 1 {
            return None;
        }
        let stmt = body[0].strip_prefix('@').unwrap_or(body[0]).trim();
        let echoed = stmt
            .strip_prefix("echo ")
            .or_else(|| stmt.strip_prefix("printf "))?;
        let unquoted = echoed.trim().trim_matches(['"', '\'']);
        return Some(unquoted.to_owned());
    }
    None
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_valid_gate_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// # Errors
/// Returns an error if the variables are malformed or reference unknown gates.
pub fn parse_justfile_job_lists(
    justfile: &str,
    gates_var: &str,
    sharded_var: &str,
    jobs_var: &str,
) -> Result<Option<CiJobLists>, String> {
    if !justfile_defines_var(justfile, gates_var)
        || !justfile_defines_var(justfile, sharded_var)
        || !justfile_defines_var(justfile, jobs_var)
    {
        return Ok(None);
    }
    let Some(gates) = justfile_ordered(justfile, gates_var) else {
        return Err(format!("`{gates_var}` is not a value read exactly"));
    };
    let Some(sharded) = justfile_ordered(justfile, sharded_var) else {
        return Err(format!("`{sharded_var}` is not a value read exactly"));
    };
    let Some(words) = justfile_ordered(justfile, jobs_var) else {
        return Err(format!("`{jobs_var}` is not one plain string"));
    };
    let gate_set: BTreeSet<&str> = gates.iter().map(String::as_str).collect();
    for word in &words {
        if word == "rest" || gate_set.contains(word.as_str()) {
            continue;
        }
        let valid_group = word.split_once('=').is_some_and(|(group_name, rhs)| {
            let members: Vec<&str> = rhs.split(',').collect();
            is_valid_ident(group_name)
                && !members.is_empty()
                && members
                    .iter()
                    .all(|m| is_valid_gate_token(m) && gate_set.contains(*m))
        });
        if !valid_group {
            return Err(format!(
                "`{jobs_var}` holds `{word}`, which is no gate of `{gates_var}`, `rest` or `NAME=gate,gate`"
            ));
        }
    }
    Ok(Some(CiJobLists {
        gates,
        sharded: sharded.into_iter().collect(),
        words,
    }))
}

#[must_use]
pub fn validate_job_lists(found: &CiJobLists, gates_var: &str, jobs_var: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let named = parse_named_jobs(&found.words);
    let mut name_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (name, _) in &named {
        *name_counts.entry(name.as_str()).or_insert(0) += 1;
    }
    for (name, count) in name_counts {
        if count > 1 {
            errors.push(format!("`{jobs_var}` names the job `{name}` {count} times"));
        }
    }
    let gate_set: BTreeSet<&str> = found.gates.iter().map(String::as_str).collect();
    for (name, gates) in &named {
        if let Some(members) = gates {
            let is_singleton_self = members.len() == 1 && members[0] == *name;
            if !is_singleton_self && (gate_set.contains(name.as_str()) || name == "rest") {
                let what = if name == "rest" {
                    "every gate no other job names"
                } else {
                    "a gate of the tier"
                };
                errors.push(format!(
                    "the group `{name}` of `{jobs_var}` has the name of {what}, whose ceiling would hold it; give the group a name of its own"
                ));
            }
        }
    }
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (name, gates) in &named {
        if let Some(members) = gates {
            for gate in members {
                if let Some(prev) = seen.get(gate) {
                    if prev != name {
                        errors.push(format!(
                            "`{gate}` runs in the jobs `{prev}` and `{name}` of `{jobs_var}`; name it in one"
                        ));
                    }
                } else {
                    seen.insert(gate.clone(), name.clone());
                }
            }
        }
    }
    let has_rest = found.words.iter().any(|w| w == "rest");
    if !has_rest {
        for gate in &found.gates {
            if !seen.contains_key(gate) {
                errors.push(format!(
                    "`{gate}` is in `{gates_var}` and no job of `{jobs_var}` runs it; add `rest`, the job of every gate no other job names"
                ));
            }
        }
    }
    errors
}

fn parse_named_jobs(words: &[String]) -> Vec<(String, Option<Vec<String>>)> {
    let mut out = Vec::new();
    for word in words {
        if word == "rest" {
            out.push((String::from("rest"), None));
        } else if let Some((name, rhs)) = word.split_once('=') {
            let members: Vec<String> = rhs
                .split(',')
                .filter(|g| !g.is_empty())
                .map(str::to_owned)
                .collect();
            out.push((name.to_owned(), Some(members)));
        } else {
            out.push((word.clone(), Some(vec![word.clone()])));
        }
    }
    out
}

#[must_use]
pub fn resolve_jobs(found: &CiJobLists) -> Vec<CiJob> {
    let named = parse_named_jobs(&found.words);
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (_, members) in &named {
        if let Some(list) = members {
            for g in list {
                taken.insert(g.clone());
            }
        }
    }
    let rest: Vec<String> = found
        .gates
        .iter()
        .filter(|g| !taken.contains(*g))
        .cloned()
        .collect();
    named
        .into_iter()
        .map(|(name, members)| CiJob {
            name,
            gates: members.unwrap_or_else(|| rest.clone()),
        })
        .collect()
}

#[must_use]
pub fn read_shard_count(binding: &str) -> Option<usize> {
    read_positive_bullet(binding, "Shards")
}

fn read_positive_bullet(binding: &str, key: &str) -> Option<usize> {
    let speed = markdown_section(binding, SPEED_SECTION);
    let bullets = markdown_bullets(&speed);
    let raw = bullets.get(key)?;
    let parsed: usize = raw.trim().parse().ok()?;
    (parsed >= 1).then_some(parsed)
}

fn gate_shard_cap(binding: &str, gate: &str, default: usize) -> usize {
    let bullet = match gate {
        PROOF_GATE | FULL_PROOF_GATE => Some("Bite shards"),
        "mutation-changed" | "mutation" => Some("Mutation shards"),
        "test-stability-changed" | "test-stability" => Some("Stability shards"),
        _ => None,
    };
    bullet
        .and_then(|key| read_positive_bullet(binding, key))
        .unwrap_or(default)
}

fn waiting_gates(binding: &str, justfile: &str) -> BTreeMap<String, String> {
    let mut rows_by_gate: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let gates_section = markdown_section(binding, "## Gates");
    for table in markdown_tables(&gates_section) {
        let gate_col = table
            .header
            .iter()
            .position(|h| h.eq_ignore_ascii_case("gate") || h.eq_ignore_ascii_case("recipe"));
        let tool_col = table
            .header
            .iter()
            .position(|h| h.eq_ignore_ascii_case("tool") || h.eq_ignore_ascii_case("command"));
        let (Some(gi), Some(ti)) = (gate_col, tool_col) else {
            continue;
        };
        for row in &table.rows {
            let gate = row[gi].trim().trim_matches('`');
            let tool = row[ti].trim();
            if !gate.is_empty() {
                rows_by_gate
                    .entry(gate.to_owned())
                    .or_default()
                    .push(tool.to_owned());
            }
        }
    }
    let mut idle = BTreeMap::new();
    for (gate, tools) in rows_by_gate {
        let all_wait = !tools.is_empty()
            && tools.iter().all(|t| {
                let lower = t.trim().trim_matches('`').to_ascii_lowercase();
                lower.starts_with("none:") || lower.starts_with("later:")
            });
        if all_wait
            && let Some(said) = justfile_echoed_recipe(justfile, &gate)
            && (said.to_ascii_lowercase().starts_with("none:")
                || said.to_ascii_lowercase().starts_with("later:"))
        {
            idle.insert(gate, tools[0].clone());
        }
    }
    idle
}

fn format_idle_line(idle: &BTreeMap<String, String>) -> String {
    let parts: Vec<String> = idle
        .iter()
        .map(|(gate, tool)| format!("`{gate}` ({})", tool.trim_matches('`')))
        .collect();
    format!(
        "ci_jobs: no runner for the gates whose every row of the binding's Gates table says none: or later: and whose recipe only says so, so each is green by its row: {}",
        parts.join(", ")
    )
}

#[must_use]
pub fn clamp_shards_by_min_mutants(
    configured_shards: usize,
    estimated_mutants: usize,
    min_mutants_per_shard: usize,
) -> usize {
    let per_shard = min_mutants_per_shard.max(1);
    let needed = estimated_mutants.div_ceil(per_shard).max(1);
    configured_shards.max(1).min(needed)
}

fn read_min_mutants_per_shard(root: &Path, binding: &str) -> usize {
    if let Some(from_binding) = read_positive_bullet(binding, "Min mutants per shard") {
        return from_binding;
    }
    if let Ok(raw) = fs::read_to_string(root.join(THRESHOLDS_PATH))
        && let Ok(parsed) = parse_toml(&raw)
    {
        for section in ["mutation", "ceilings"] {
            if let Some(val) = parsed
                .get(section)
                .and_then(TomlValue::as_table)
                .and_then(|t| t.get("min_mutants_per_shard"))
                .and_then(TomlValue::as_i64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n >= 1)
            {
                return val;
            }
        }
    }
    DEFAULT_MIN_MUTANTS_PER_SHARD
}

fn count_line_mutant_sites(code_line: &str) -> usize {
    let mut ops = 1usize;
    for needle in [
        "==", "!=", "&&", "||", "<=", ">=", " + ", " - ", " * ", "if ", "match ", "return ",
    ] {
        ops = ops.saturating_add(code_line.matches(needle).count());
    }
    ops
}

fn estimate_changed_mutants(root: &Path) -> Option<usize> {
    let base = base_commit(root, None)?;
    let range = format!("{base}...HEAD");
    let diff = run_git(
        root,
        &[
            "diff",
            "--unified=0",
            "--no-color",
            &range,
            "--",
            "*.rs",
            "*.ts",
            "*.tsx",
            "*.js",
            "*.jsx",
            "*.mjs",
            "*.py",
            "*.go",
        ],
    )
    .unwrap_or_default();
    let mut mutants = 0usize;
    for raw in diff.lines() {
        let Some(added) = raw.strip_prefix('+') else {
            continue;
        };
        if raw.starts_with("+++") {
            continue;
        }
        let trimmed = added.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with("use ")
            || trimmed.starts_with("import ")
            || matches!(trimmed, "{" | "}" | "};" | ")" | ");")
        {
            continue;
        }
        mutants = mutants.saturating_add(count_line_mutant_sites(trimmed));
    }
    Some(mutants)
}

fn effective_gate_shards(
    root: Option<&Path>,
    binding: &str,
    gate: &str,
    configured: usize,
) -> usize {
    if gate == "mutation-changed"
        && configured > 1
        && let Some(r) = root
        && let Some(est) = estimate_changed_mutants(r)
    {
        let min_per = read_min_mutants_per_shard(r, binding);
        return clamp_shards_by_min_mutants(configured, est, min_per);
    }
    configured
}

fn shape_from_ratchet_toml(root: &Path, deep: bool) -> Result<Option<CiShape>, String> {
    let cfg_path = root.join(CONFIG_FILENAME);
    if !cfg_path.is_file() {
        return Ok(None);
    }
    let cfg = RatchetConfig::load(&cfg_path).map_err(|e| format!("{CONFIG_FILENAME}: {e}"))?;
    let binding = fs::read_to_string(root.join(BINDING_PATH)).unwrap_or_default();
    let tier_str = if deep { "2" } else { "1" };
    let tier_label = if deep { "tier2" } else { "tier1" };
    let mut short = Vec::new();
    let mut long = Vec::new();
    let mut matrix = Vec::new();
    let mut max_shards: usize = read_shard_count(&binding).unwrap_or(1);
    for gate in &cfg.gates {
        if gate.tier != tier_str {
            continue;
        }
        let raw_shards = gate.shards.map_or(1, |s| s as usize);
        if raw_shards > 1 {
            let shards = effective_gate_shards(Some(root), &binding, &gate.name, raw_shards);
            max_shards = max_shards.max(shards);
            long.push(gate.name.clone());
            for shard in 1..=shards {
                matrix.push(CiLongEntry {
                    gate: gate.name.clone(),
                    shard,
                    shards,
                });
            }
        } else {
            short.push(gate.name.clone());
        }
    }
    Ok(Some(CiShape {
        count: max_shards,
        tier: String::from(tier_label),
        short,
        long,
        matrix,
        notices: Vec::new(),
    }))
}

/// # Errors
/// Returns an error if `justfile`/`ratchet.toml` or `docs/process/binding.md` is missing or invalid.
pub fn shape_ci_jobs(root: &Path, deep: bool) -> Result<CiShape, String> {
    let justfile_path = root.join("justfile");
    let binding = fs::read_to_string(root.join(BINDING_PATH)).unwrap_or_default();
    if !justfile_path.is_file() {
        if let Some(shape) = shape_from_ratchet_toml(root, deep)? {
            return Ok(shape);
        }
        return Err(if deep {
            String::from("justfile: no `tier2_gates` to read the tier 2 jobs from")
        } else {
            String::from(
                "justfile: no `tier1_gates`, `tier1_sharded` and `tier1_jobs` to read the jobs from",
            )
        });
    }
    let justfile =
        fs::read_to_string(&justfile_path).map_err(|e| format!("justfile: cannot read: {e}"))?;
    if deep {
        if justfile_defines_var(&justfile, "tier2_jobs")
            && let Some(found) =
                parse_justfile_job_lists(&justfile, "tier2_gates", "tier2_sharded", "tier2_jobs")?
        {
            return shape_from_lists(Some(root), &justfile, &binding, &found, "tier2");
        }
        let Some(gates) = justfile_ordered(&justfile, "tier2_gates") else {
            if let Some(shape) = shape_from_ratchet_toml(root, true)? {
                return Ok(shape);
            }
            return Err(String::from(
                "justfile: no `tier2_gates` to read the tier 2 jobs from",
            ));
        };
        let Some(sharded) = justfile_ordered(&justfile, "tier2_sharded") else {
            return Err(String::from(
                "justfile: no `tier2_sharded` to read the tier 2 jobs from",
            ));
        };
        let Some(count) = read_shard_count(&binding) else {
            return Err(format!("{BINDING_PATH}: no '- Shards: N' line"));
        };
        let idle = waiting_gates(&binding, &justfile);
        let mut shown = BTreeMap::new();
        for g in gates.iter().chain(sharded.iter()) {
            if let Some(tool) = idle.get(g) {
                shown.insert(g.clone(), tool.clone());
            }
        }
        let notices = if shown.is_empty() {
            Vec::new()
        } else {
            vec![format_idle_line(&shown)]
        };
        let long: Vec<String> = sharded
            .into_iter()
            .filter(|g| !idle.contains_key(g))
            .collect();
        let long_set: BTreeSet<&str> = long.iter().map(String::as_str).collect();
        let short: Vec<String> = gates
            .into_iter()
            .filter(|g| !idle.contains_key(g) && !long_set.contains(g.as_str()))
            .collect();
        let matrix = build_long_matrix(Some(root), &binding, &long, count);
        return Ok(CiShape {
            count,
            tier: String::from("tier2"),
            short,
            long,
            matrix,
            notices,
        });
    }
    let maybe_found =
        parse_justfile_job_lists(&justfile, "tier1_gates", "tier1_sharded", "tier1_jobs")?;
    let Some(found) = maybe_found else {
        if let Some(shape) = shape_from_ratchet_toml(root, false)? {
            return Ok(shape);
        }
        return Err(String::from(
            "justfile: no `tier1_gates`, `tier1_sharded` and `tier1_jobs` to read the jobs from",
        ));
    };
    shape_from_lists(Some(root), &justfile, &binding, &found, "tier1")
}

fn shape_from_lists(
    root: Option<&Path>,
    justfile: &str,
    binding: &str,
    found: &CiJobLists,
    tier: &str,
) -> Result<CiShape, String> {
    let Some(count) = read_shard_count(binding) else {
        return Err(format!("{BINDING_PATH}: no '- Shards: N' line"));
    };
    let (gates_var, jobs_var) = if tier == "tier2" {
        ("tier2_gates", "tier2_jobs")
    } else {
        ("tier1_gates", "tier1_jobs")
    };
    let problems = validate_job_lists(found, gates_var, jobs_var);
    if !problems.is_empty() {
        return Err(problems
            .into_iter()
            .map(|p| format!("justfile: {p}"))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let idle = waiting_gates(binding, justfile);
    let resolved = resolve_jobs(found);
    let mut kept_jobs = Vec::new();
    let mut shown_idle = BTreeMap::new();
    for job in resolved {
        let mut active_gates = Vec::new();
        for g in job.gates {
            if let Some(tool) = idle.get(&g) {
                shown_idle.insert(g, tool.clone());
            } else {
                active_gates.push(g);
            }
        }
        if !active_gates.is_empty() {
            kept_jobs.push(CiJob {
                name: job.name,
                gates: active_gates,
            });
        }
    }
    let notices = if shown_idle.is_empty() {
        Vec::new()
    } else {
        vec![format_idle_line(&shown_idle)]
    };
    let long: Vec<String> = kept_jobs
        .iter()
        .filter(|j| j.alone() && found.sharded.contains(&j.name))
        .map(|j| j.name.clone())
        .collect();
    let long_set: BTreeSet<&str> = long.iter().map(String::as_str).collect();
    let short: Vec<String> = kept_jobs
        .iter()
        .filter(|j| !long_set.contains(j.name.as_str()))
        .map(|j| j.name.clone())
        .collect();
    let matrix = build_long_matrix(root, binding, &long, count);
    Ok(CiShape {
        count,
        tier: tier.to_owned(),
        short,
        long,
        matrix,
        notices,
    })
}

fn build_long_matrix(
    root: Option<&Path>,
    binding: &str,
    long: &[String],
    count: usize,
) -> Vec<CiLongEntry> {
    let mut entries = Vec::new();
    for gate in long {
        let configured = gate_shard_cap(binding, gate, count);
        let shards = effective_gate_shards(root, binding, gate, configured);
        for shard in 1..=shards {
            entries.push(CiLongEntry {
                gate: gate.clone(),
                shard,
                shards,
            });
        }
    }
    entries
}

#[derive(Debug, Clone)]
pub struct CiRunJobOptions {
    pub root: PathBuf,
    pub name: String,
    pub deep: bool,
    pub runner: String,
    pub jobs: Option<usize>,
    pub report: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRunJobOutcome {
    pub exit_code: i32,
    pub stdout: String,
}

fn select_ci_job(root: &Path, name: &str, deep: bool) -> Result<CiJob, String> {
    let justfile_path = root.join("justfile");
    if justfile_path.is_file() {
        let justfile = fs::read_to_string(&justfile_path)
            .map_err(|e| format!("justfile: cannot read: {e}"))?;
        let (gates_var, sharded_var, jobs_var) = if deep {
            ("tier2_gates", "tier2_sharded", "tier2_jobs")
        } else {
            ("tier1_gates", "tier1_sharded", "tier1_jobs")
        };
        if let Some(found) =
            parse_justfile_job_lists(&justfile, gates_var, sharded_var, jobs_var)
                .map_err(|r| format!("justfile: {r}, so no job `{name}` is read from it"))?
        {
            if let Some(job) = resolve_jobs(&found).into_iter().find(|j| j.name == name) {
                return Ok(job);
            }
            return Err(format!("justfile: `{jobs_var}` names no job `{name}`"));
        }
        if deep {
            let gates = justfile_ordered(&justfile, "tier2_gates").unwrap_or_default();
            if gates.iter().any(|g| g == name) {
                return Ok(CiJob {
                    name: name.to_owned(),
                    gates: vec![name.to_owned()],
                });
            }
            return Err(format!("justfile: `tier2_gates` names no gate `{name}`"));
        }
        return Err(format!("justfile: `tier1_jobs` names no job `{name}`"));
    }
    let cfg_path = root.join(CONFIG_FILENAME);
    if cfg_path.is_file() {
        let cfg = RatchetConfig::load(&cfg_path).map_err(|e| format!("{CONFIG_FILENAME}: {e}"))?;
        let tier_str = if deep { "2" } else { "1" };
        if cfg
            .gates
            .iter()
            .any(|g| g.tier == tier_str && g.name == name)
        {
            return Ok(CiJob {
                name: name.to_owned(),
                gates: vec![name.to_owned()],
            });
        }
    }
    Err(format!("justfile: `tier1_jobs` names no job `{name}`"))
}

struct GateRunRecord {
    gate: String,
    code: i32,
    secs: f64,
    cpu_secs: f64,
    body: String,
}

fn execute_parallel_gates(
    opts: &CiRunJobOptions,
    gates: &[String],
    prog: &str,
    base_args: &[String],
) -> Vec<GateRunRecord> {
    let max_workers = opts.jobs.unwrap_or(4).max(1);
    let queue = Arc::new(Mutex::new(VecDeque::from(gates.to_vec())));
    let results: Arc<Mutex<Vec<GateRunRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let worker_count = max_workers.min(gates.len());
    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let q = Arc::clone(&queue);
        let res = Arc::clone(&results);
        let prog_s = prog.to_owned();
        let base_s = base_args.to_vec();
        let root_p = opts.root.clone();
        handles.push(thread::spawn(move || {
            loop {
                let gate = q
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front();
                let Some(gate) = gate else {
                    break;
                };
                let started = Instant::now();
                let (run, cpu_secs) = measure_child_cpu(|| {
                    Command::new(&prog_s)
                        .args(&base_s)
                        .arg(&gate)
                        .current_dir(&root_p)
                        .output()
                });
                let secs = started.elapsed().as_secs_f64();
                let (code, body) = match run {
                    Ok(out) => {
                        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
                        s.push_str(&String::from_utf8_lossy(&out.stderr));
                        (out.status.code().unwrap_or(1), s)
                    }
                    Err(e) => (127, format!("failed to execute {prog_s} {gate}: {e}\n")),
                };
                res.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(GateRunRecord {
                        gate,
                        code,
                        secs,
                        cpu_secs,
                        body,
                    });
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    std::mem::take(
        &mut *results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn append_gate_timing_record(
    root: &Path,
    rep: &Path,
    key: &str,
    secs: f64,
    cpu_secs: f64,
    code: i32,
    stamp: &[(String, JsonValue)],
) {
    let mut fields = vec![
        (String::from("key"), JsonValue::Str(key.to_owned())),
        (String::from("seconds"), json_f64(secs)),
        (String::from("cpu"), json_f64(cpu_secs)),
        (
            String::from("status"),
            JsonValue::Str(String::from(if code == 0 { "green" } else { "failed" })),
        ),
        (String::from("exit"), JsonValue::I64(i64::from(code))),
    ];
    fields.extend(stamp.iter().cloned());
    let _ = append_jsonl(&root.join(rep), &JsonValue::Object(fields));
}

/// # Errors
/// Returns an error if the requested job name is unknown or cannot be executed.
pub fn run_ci_job(opts: &CiRunJobOptions) -> Result<CiRunJobOutcome, String> {
    let job = select_ci_job(&opts.root, &opts.name, opts.deep)?;
    let runner_words = shell_split(&opts.runner);
    let Some((prog, base_args)) = runner_words.split_first() else {
        return Err(String::from("ci jobs: --runner is empty"));
    };
    if job.alone() {
        let started = Instant::now();
        let (output_res, cpu_secs) = measure_child_cpu(|| {
            Command::new(prog)
                .args(base_args)
                .arg(&job.name)
                .current_dir(&opts.root)
                .output()
        });
        let output = output_res.map_err(|e| format!("ci jobs: failed to run {prog}: {e}"))?;
        let secs = started.elapsed().as_secs_f64();
        let code = output.status.code().unwrap_or(1);
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.stderr.is_empty() {
            combined.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        if let Some(ref rep) = opts.report {
            let stamp = run_stamp(&opts.root, None);
            append_gate_timing_record(&opts.root, rep, &job.name, secs, cpu_secs, code, &stamp);
        }
        return Ok(CiRunJobOutcome {
            exit_code: code,
            stdout: combined,
        });
    }
    let finished = execute_parallel_gates(opts, &job.gates, prog, base_args);
    let mut out_text = String::new();
    let mut overall_exit = 0;
    let stamp = run_stamp(&opts.root, None);
    for item in &finished {
        let _ = writeln!(out_text, "==> {} <==", item.gate);
        out_text.push_str(&item.body);
        if !item.body.is_empty() && !item.body.ends_with('\n') {
            out_text.push('\n');
        }
        let how = if item.code == 0 {
            String::from("green")
        } else {
            overall_exit = item.code;
            format!("red (exit {})", item.code)
        };
        let _ = writeln!(
            out_text,
            "parallel: {}: {how} in {:.1}s",
            item.gate, item.secs
        );
        if let Some(ref rep) = opts.report {
            append_gate_timing_record(
                &opts.root,
                rep,
                &item.gate,
                item.secs,
                item.cpu_secs,
                item.code,
                &stamp,
            );
        }
    }
    if let Some(ref rep) = opts.report {
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from(GROUP_KIND)),
            ),
            (String::from("job"), JsonValue::Str(job.name)),
            (
                String::from("gates"),
                JsonValue::Array(job.gates.into_iter().map(JsonValue::Str).collect()),
            ),
        ];
        fields.extend(stamp);
        let _ = append_jsonl(&opts.root.join(rep), &JsonValue::Object(fields));
    }
    Ok(CiRunJobOutcome {
        exit_code: overall_exit,
        stdout: out_text,
    })
}

// ============================================================================
// 2. BUDGET & LOOP BUDGET (`ratchet ci budget`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverPolicy {
    Block,
    Report,
}

#[derive(Debug, Clone)]
pub struct BudgetOptions {
    pub root: PathBuf,
    pub key: String,
    pub file: PathBuf,
    pub report: Option<PathBuf>,
    pub tier: Option<String>,
    pub over: OverPolicy,
    pub work: Vec<String>,
    pub set_headroom: Option<f64>,
    pub command: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BudgetOutcome {
    pub key: String,
    pub seconds: f64,
    pub ceiling: Option<f64>,
    pub exit_code: i32,
    pub tier: Option<String>,
    pub blocks: bool,
}

impl BudgetOutcome {
    #[must_use]
    pub fn over(&self) -> bool {
        self.ceiling.is_some_and(|c| self.seconds > c)
    }

    #[must_use]
    pub fn share(&self) -> Option<f64> {
        let c = self.ceiling?;
        if c == 0.0 {
            None
        } else {
            Some(100.0 * self.seconds / c)
        }
    }

    #[must_use]
    pub fn status(&self) -> &'static str {
        if self.exit_code != 0 {
            "failed"
        } else if self.ceiling.is_none() {
            "unbounded"
        } else if self.over() {
            "red"
        } else {
            "green"
        }
    }

    #[must_use]
    pub fn near(&self) -> bool {
        self.status() == "green" && self.share().unwrap_or(0.0) >= WARN_SHARE
    }

    #[must_use]
    pub fn verdict(&self) -> i32 {
        if self.exit_code != 0 {
            return self.exit_code;
        }
        i32::from(self.over() && self.blocks)
    }

    #[must_use]
    pub fn format_line(&self) -> String {
        let whose = self
            .tier
            .as_deref()
            .map_or_else(String::new, |t| format!(" of {t}"));
        let bound = self.ceiling.map_or_else(
            || String::from("no ceiling recorded"),
            |c| format!("ceiling {}s", format_compact_f64(c)),
        );
        let used = if self.status() == "green"
            && let Some(share) = self.share()
        {
            format!(", {share:.0}% used")
        } else {
            String::new()
        };
        let tail = if self.status() == "red" && !self.blocks {
            "red, reported and not blocking (--over report)"
        } else {
            self.status()
        };
        format!(
            "ratchet-budget: {} took {:.1}s ({bound}{whose}{used}): {tail}",
            self.key, self.seconds
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkOutcome {
    pub gate: String,
    pub count: String,
    pub measured: Option<f64>,
    pub ceiling: f64,
}

impl WorkOutcome {
    #[must_use]
    pub fn over(&self) -> bool {
        !self
            .measured
            .is_some_and(|m| m.is_finite() && m > 0.0 && m <= self.ceiling)
    }

    #[must_use]
    pub fn verdict(&self) -> i32 {
        i32::from(self.over())
    }

    #[must_use]
    pub fn format_line(&self) -> String {
        match self.measured {
            Some(m) if m > 0.0 => {
                let status = if self.over() { "red" } else { "green" };
                format!(
                    "ratchet-budget: work {}.{} was {} (ceiling {}): {status}",
                    self.gate,
                    self.count,
                    format_compact_f64(m),
                    format_compact_f64(self.ceiling)
                )
            }
            _ => format!(
                "ratchet-budget: work {}.{} missing (ceiling {}): red",
                self.gate,
                self.count,
                format_compact_f64(self.ceiling)
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BudgetRunResult {
    pub exit_code: i32,
    pub lines: Vec<String>,
    pub outcome: Option<BudgetOutcome>,
}

fn finite_nonneg_map(table: Option<&TomlValue>) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    let Some(map) = table.and_then(TomlValue::as_table) else {
        return out;
    };
    for (k, v) in map {
        if let Some(n) = v.as_f64()
            && n.is_finite()
            && n >= 0.0
        {
            out.insert(k.clone(), n);
        }
    }
    out
}

#[must_use]
pub fn scoped_seconds_ceilings(text: &str, in_ci: bool) -> BTreeMap<String, f64> {
    let Ok(parsed) = parse_toml(text) else {
        return BTreeMap::new();
    };
    let Some(ceilings) = parsed.get("ceilings").and_then(TomlValue::as_table) else {
        return BTreeMap::new();
    };
    let mut merged = finite_nonneg_map(ceilings.get("seconds"));
    let scope_key = if in_ci { "ci_seconds" } else { "local_seconds" };
    for (k, v) in finite_nonneg_map(ceilings.get(scope_key)) {
        merged.insert(k, v);
    }
    if let Some(per_gate) = ceilings.get("per_gate") {
        for (k, v) in finite_nonneg_map(Some(per_gate)) {
            merged.entry(k).or_insert(v);
        }
    }
    for (toml_key, tier_key) in [
        ("tier0_seconds", "tier0"),
        ("tier1_seconds", "tier1"),
        ("tier2_seconds", "tier2"),
    ] {
        if let Some(val) = ceilings.get(toml_key).and_then(TomlValue::as_f64)
            && val.is_finite()
            && val >= 0.0
        {
            merged.entry(String::from(tier_key)).or_insert(val);
        }
    }
    merged
}

#[must_use]
pub fn read_loop_ceiling(text: &str, local: bool) -> Option<f64> {
    let parsed = parse_toml(text).ok()?;
    let ceilings = parsed.get("ceilings")?.as_table()?;
    let loop_tbl = ceilings.get("loop")?.as_table()?;
    let scoped_key = if local { "local_seconds" } else { "ci_seconds" };
    if let Some(v) = loop_tbl.get(scoped_key).and_then(TomlValue::as_f64)
        && v.is_finite()
        && v > 0.0
    {
        return Some(v);
    }
    let fallback = loop_tbl.get("seconds").and_then(TomlValue::as_f64)?;
    (fallback.is_finite() && fallback > 0.0).then_some(fallback)
}

#[must_use]
pub fn read_work_ceilings(text: &str, gate: &str) -> BTreeMap<String, f64> {
    let Ok(parsed) = parse_toml(text) else {
        return BTreeMap::new();
    };
    let work = parsed
        .get("ceilings")
        .and_then(TomlValue::as_table)
        .and_then(|c| c.get("work"))
        .and_then(TomlValue::as_table)
        .and_then(|w| w.get(gate));
    finite_nonneg_map(work)
}

#[must_use]
pub fn held_ceiling(
    text: &str,
    key: &str,
    tier: Option<&str>,
    in_ci: bool,
) -> (Option<f64>, Option<String>) {
    if key == LOOP_JOB || tier == Some(LOOP_JOB) {
        if let Some(loop_val) = read_loop_ceiling(text, !in_ci) {
            return (Some(loop_val), Some(String::from(LOOP_JOB)));
        }
    }
    let map = scoped_seconds_ceilings(text, in_ci);
    let own = map.get(key).copied();
    let shared = tier.and_then(|t| map.get(t).copied());
    if key == PROOF_GATE {
        let full = map.get(FULL_PROOF_GATE).copied();
        if let Some(o) = own
            && full.is_none_or(|f| o <= f)
        {
            return (Some(o), None);
        }
        if let Some(f) = full {
            return (Some(f), Some(String::from(FULL_PROOF_GATE)));
        }
        if let (Some(s), Some(t)) = (shared, tier) {
            return (Some(s), Some(t.to_owned()));
        }
        return (None, None);
    }
    if let (Some(s), Some(t)) = (shared, tier)
        && own.is_none_or(|o| s < o)
    {
        return (Some(s), Some(t.to_owned()));
    }
    (own, None)
}

#[must_use]
pub fn parse_work_lines(text: &str) -> BTreeMap<String, f64> {
    let mut found = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("ratchet-work:") else {
            continue;
        };
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() != 2 {
            continue;
        }
        let name = parts[0];
        let valid_name = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if valid_name
            && let Ok(val) = parts[1].parse::<f64>()
            && val.is_finite()
        {
            found.insert(name.to_owned(), val);
        }
    }
    found
}

#[must_use]
pub fn with_toml_table_entry(text: &str, table: &str, key: &str, value: f64) -> String {
    let rendered_key = format_toml_key(key);
    let rendered_line = format!("{rendered_key} = {}", format_compact_f64(value));
    let header_needle = format!("[{table}]");
    let lines: Vec<&str> = text.lines().collect();
    let header_idx = lines.iter().position(|l| l.trim() == header_needle);
    let Some(h_idx) = header_idx else {
        let mut out = String::from(text);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        let _ = writeln!(out, "{header_needle}\n{rendered_line}");
        return out;
    };
    let end_idx = lines[h_idx + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |rel| h_idx + 1 + rel);
    let mut out_lines: Vec<String> = lines.iter().map(|s| (*s).to_owned()).collect();
    let mut replaced = false;
    for line in &mut out_lines[h_idx + 1..end_idx] {
        let trimmed = line.trim_start();
        if let Some(after) = trimmed.strip_prefix(&rendered_key)
            && after.trim_start().starts_with('=')
        {
            line.clone_from(&rendered_line);
            replaced = true;
            break;
        }
    }
    if !replaced {
        let mut insert_at = end_idx;
        while insert_at > h_idx + 1 && out_lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        out_lines.insert(insert_at, rendered_line);
    }
    let mut out = out_lines.join("\n");
    out.push('\n');
    out
}

#[must_use]
pub fn qualifying_seconds(records: &[JsonValue], key: &str) -> Vec<f64> {
    let mut found = Vec::new();
    for rec in records {
        if rec.get("kind").is_some() {
            continue;
        }
        if rec.get("key").and_then(JsonValue::as_str) != Some(key) {
            continue;
        }
        if !matches!(
            rec.get("status").and_then(JsonValue::as_str),
            Some("green" | "unbounded")
        ) {
            continue;
        }
        if rec.get("exit").and_then(JsonValue::as_i64) != Some(0) {
            continue;
        }
        if let Some(secs) = rec.get("seconds").and_then(JsonValue::as_f64)
            && secs.is_finite()
            && secs >= 0.0
        {
            found.push(secs);
        }
    }
    if found.len() > MAX_SET_RUNS {
        found.drain(..found.len() - MAX_SET_RUNS);
    }
    found
}

#[must_use]
pub fn qualifying_work(
    records: &[JsonValue],
    gate: &str,
    count: &str,
    ceiling: Option<f64>,
) -> Vec<f64> {
    let mut found = Vec::new();
    for rec in records {
        if rec.get("kind").is_some()
            || rec.get("key").and_then(JsonValue::as_str) != Some(gate)
            || !matches!(
                rec.get("status").and_then(JsonValue::as_str),
                Some("green" | "unbounded")
            )
            || rec.get("exit").and_then(JsonValue::as_i64) != Some(0)
        {
            continue;
        }
        if let Some(val) = rec
            .get("work")
            .and_then(|w| w.get(count))
            .and_then(JsonValue::as_f64)
            && val.is_finite()
            && val > 0.0
            && ceiling.is_none_or(|c| val <= c)
        {
            found.push(val);
        }
    }
    if found.len() > MAX_SET_RUNS {
        found.drain(..found.len() - MAX_SET_RUNS);
    }
    found
}

#[must_use]
pub fn lowered_ceiling(existing: Option<f64>, measured: f64, headroom: f64) -> Option<f64> {
    let proposed = (measured * headroom).ceil();
    if existing.is_none_or(|e| proposed < e) {
        Some(proposed)
    } else {
        None
    }
}

#[must_use]
pub fn lowering_offer(
    key: &str,
    existing: f64,
    records: &[JsonValue],
    headroom: f64,
) -> Option<(f64, usize)> {
    let runs = qualifying_seconds(records, key);
    if runs.len() < MIN_SET_RUNS {
        return None;
    }
    let max_run = runs.iter().copied().fold(0.0_f64, f64::max);
    let proposed = (max_run * headroom).ceil();
    if proposed <= existing * LOWER_SHARE && proposed < existing {
        Some((proposed, runs.len()))
    } else {
        None
    }
}

fn load_thresholds_text(root: &Path, file: &Path) -> (PathBuf, String) {
    let primary = root.join(file);
    if primary.is_file() {
        let text = fs::read_to_string(&primary).unwrap_or_default();
        return (primary, text);
    }
    let fallback = root.join(CONFIG_FILENAME);
    if file == Path::new(THRESHOLDS_PATH) && fallback.is_file() {
        let text = fs::read_to_string(&fallback).unwrap_or_default();
        return (primary, text);
    }
    (primary, String::new())
}

fn apply_set_ceiling(
    thresholds_path: &Path,
    mut text: String,
    key: &str,
    work_counts: &[String],
    headroom: f64,
    report_path: &Path,
) -> Result<(String, Vec<String>), String> {
    let mut lines = Vec::new();
    let all_records = read_jsonl(report_path);
    if !work_counts.is_empty() {
        for count in work_counts {
            let existing = read_work_ceilings(&text, key).get(count).copied();
            let runs = qualifying_work(&all_records, key, count, existing);
            if runs.len() < MIN_SET_RUNS {
                lines.push(format!(
                    "ratchet-budget: ceilings.work.{key}.{count} needs {MIN_SET_RUNS} green runs to set, has {}",
                    runs.len()
                ));
                continue;
            }
            let max_run = runs.iter().copied().fold(0.0_f64, f64::max);
            if let Some(new_val) = lowered_ceiling(existing, max_run, headroom) {
                let table = format!("ceilings.work.{}", format_toml_key(key));
                text = with_toml_table_entry(&text, &table, count, new_val);
                atomic_write(thresholds_path, &text)?;
                lines.push(format!(
                    "ratchet-budget: ceilings.work.{key}.{count} set to {}",
                    format_compact_f64(new_val)
                ));
            }
        }
        return Ok((text, lines));
    }
    if key == PROOF_GATE {
        lines.push(format!(
            "ratchet-budget: the owner records ceilings.seconds.{PROOF_GATE} by hand; --set skips it"
        ));
        return Ok((text, lines));
    }
    let runs = qualifying_seconds(&all_records, key);
    if runs.len() < MIN_SET_RUNS {
        lines.push(format!(
            "ratchet-budget: ceilings.seconds.{key} needs {MIN_SET_RUNS} green runs to set, has {}",
            runs.len()
        ));
        return Ok((text, lines));
    }
    let max_run = runs.iter().copied().fold(0.0_f64, f64::max);
    let existing = if key == LOOP_JOB {
        read_loop_ceiling(&text, !is_ci())
    } else {
        scoped_seconds_ceilings(&text, is_ci()).get(key).copied()
    };
    if let Some(new_val) = lowered_ceiling(existing, max_run, headroom) {
        let table = if key == LOOP_JOB {
            "ceilings.loop"
        } else {
            "ceilings.seconds"
        };
        let entry_key = if key == LOOP_JOB { "seconds" } else { key };
        text = with_toml_table_entry(&text, table, entry_key, new_val);
        atomic_write(thresholds_path, &text)?;
        lines.push(format!(
            "ratchet-budget: {table}.{entry_key} set to {}",
            format_compact_f64(new_val)
        ));
    }
    Ok((text, lines))
}

fn append_budget_record(
    rep_path: &Path,
    opts: &BudgetOptions,
    outcome: &BudgetOutcome,
    cpu_secs: f64,
    work_measured: &BTreeMap<String, f64>,
    tree: Option<&str>,
) {
    let mut fields = vec![
        (String::from("key"), JsonValue::Str(outcome.key.clone())),
        (String::from("seconds"), json_f64(outcome.seconds)),
        (String::from("cpu"), json_f64(cpu_secs)),
        (
            String::from("ceiling"),
            outcome.ceiling.map_or(JsonValue::Null, json_f64),
        ),
        (
            String::from("status"),
            JsonValue::Str(String::from(outcome.status())),
        ),
        (
            String::from("exit"),
            JsonValue::I64(i64::from(outcome.exit_code)),
        ),
    ];
    if let Some(ref t) = opts.tier {
        fields.push((String::from("tier"), JsonValue::Str(t.clone())));
    }
    if !work_measured.is_empty() {
        fields.push((
            String::from("work"),
            JsonValue::Object(
                work_measured
                    .iter()
                    .map(|(k, v)| (k.clone(), json_f64(*v)))
                    .collect(),
            ),
        ));
    }
    fields.extend(run_stamp(&opts.root, tree));
    let _ = append_jsonl(rep_path, &JsonValue::Object(fields));
}

fn settle_budget_after_run(
    thresholds_path: &Path,
    text: String,
    opts: &BudgetOptions,
    outcome: &BudgetOutcome,
    report_to: Option<&Path>,
    in_ci: bool,
) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    if let (Some(headroom), Some(rep_path)) = (opts.set_headroom, report_to) {
        if outcome.exit_code == 0 || (opts.key == PROOF_GATE && opts.work.is_empty()) {
            let (_updated, set_lines) = apply_set_ceiling(
                thresholds_path,
                text,
                &opts.key,
                &opts.work,
                headroom,
                rep_path,
            )?;
            lines.extend(set_lines);
        }
    } else if outcome.exit_code == 0
        && let Some(rep_path) = report_to
    {
        let all_records = read_jsonl(rep_path);
        if outcome.status() == "green"
            && let Some(own) = scoped_seconds_ceilings(&text, in_ci)
                .get(&opts.key)
                .copied()
            && let Some((proposed, count)) =
                lowering_offer(&opts.key, own, &all_records, DEFAULT_HEADROOM)
        {
            lines.push(format!(
                "ratchet-budget: ceilings.seconds.{} can be lowered from {}s to {}s ({count} green runs)",
                opts.key,
                format_compact_f64(own),
                format_compact_f64(proposed)
            ));
        }
    }
    Ok(lines)
}

fn format_outcome_lines(outcome: &BudgetOutcome) -> Vec<String> {
    let mut lines = Vec::new();
    let main_line = outcome.format_line();
    lines.push(main_line.clone());
    if outcome.status() == "red" && !outcome.blocks {
        lines.push(format!("::warning title=ratchet-budget::{main_line}"));
    }
    if outcome.near()
        && let Some(share) = outcome.share()
    {
        lines.push(format!(
            "::warning title=ratchet-budget::ratchet-budget: {} used {share:.0}% of its ceiling, over the {}% a green run may take before runner variance turns it red",
            outcome.key,
            format_compact_f64(WARN_SHARE)
        ));
    }
    lines
}

fn resolve_budget_report_target(opts: &BudgetOptions) -> (Option<PathBuf>, Option<String>) {
    let report_to = (opts.report.is_some() || opts.set_headroom.is_some()).then(|| {
        opts.root
            .join(opts.report.as_deref().unwrap_or(Path::new(TIMING_PATH)))
    });
    let tree = report_to.as_ref().map(|_| tree_id(&opts.root));
    (report_to, tree)
}

/// # Errors
/// Returns an error if the command fails to spawn or thresholds cannot be updated.
pub fn run_budget(
    opts: &BudgetOptions,
    child_out: &mut dyn Write,
) -> Result<BudgetRunResult, String> {
    let (thresholds_path, text) = load_thresholds_text(&opts.root, &opts.file);
    let Some(ref cmd) = opts.command else {
        let Some(headroom) = opts.set_headroom else {
            return Err(String::from("the command to time follows '--'"));
        };
        let report_path = opts
            .root
            .join(opts.report.as_deref().unwrap_or(Path::new(TIMING_PATH)));
        let (_, lines) = apply_set_ceiling(
            &thresholds_path,
            text,
            &opts.key,
            &opts.work,
            headroom,
            &report_path,
        )?;
        return Ok(BudgetRunResult {
            exit_code: 0,
            lines,
            outcome: None,
        });
    };
    let Some((prog, args)) = cmd.split_first() else {
        return Ok(BudgetRunResult {
            exit_code: 2,
            lines: vec![String::from("ratchet-budget: no command to time")],
            outcome: None,
        });
    };
    let (report_to, tree) = resolve_budget_report_target(opts);
    let started = Instant::now();
    let (output_res, cpu_secs) = measure_child_cpu(|| {
        Command::new(prog)
            .args(args)
            .current_dir(&opts.root)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .output()
    });
    let output = output_res.map_err(|e| format!("ratchet-budget: cannot run {prog}: {e}"))?;
    let seconds = started.elapsed().as_secs_f64();
    let _ = child_out.write_all(&output.stdout);
    let work_measured = parse_work_lines(&String::from_utf8_lossy(&output.stdout));
    let in_ci = is_ci();
    let (ceiling, tier_label) = held_ceiling(&text, &opts.key, opts.tier.as_deref(), in_ci);
    let outcome = BudgetOutcome {
        key: opts.key.clone(),
        seconds,
        ceiling,
        exit_code: output.status.code().unwrap_or(1),
        tier: tier_label,
        blocks: opts.over == OverPolicy::Block,
    };
    let mut lines = format_outcome_lines(&outcome);
    let work_results: Vec<WorkOutcome> = read_work_ceilings(&text, &opts.key)
        .into_iter()
        .map(|(count, ceil)| WorkOutcome {
            gate: opts.key.clone(),
            measured: work_measured.get(&count).copied(),
            count,
            ceiling: ceil,
        })
        .collect();
    lines.extend(work_results.iter().map(WorkOutcome::format_line));
    if let Some(ref rep_path) = report_to {
        append_budget_record(
            rep_path,
            opts,
            &outcome,
            cpu_secs,
            &work_measured,
            tree.as_deref(),
        );
    }
    lines.extend(settle_budget_after_run(
        &thresholds_path,
        text,
        opts,
        &outcome,
        report_to.as_deref(),
        in_ci,
    )?);
    let verdict = outcome.verdict();
    let final_exit = if verdict != 0 {
        verdict
    } else {
        work_results
            .iter()
            .find_map(|w| (w.verdict() != 0).then_some(w.verdict()))
            .unwrap_or(0)
    };
    Ok(BudgetRunResult {
        exit_code: final_exit,
        lines,
        outcome: Some(outcome),
    })
}

// ============================================================================
// 3. FORGE RUNS (`ratchet ci forge-runs`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullSpec {
    pub number: i64,
    pub sha: String,
    pub branch: String,
    pub base: String,
    pub repository: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeDoubt {
    pub code: &'static str,
    pub text: String,
    pub owner: bool,
}

impl PullSpec {
    fn is_twin(&self, pull: &JsonValue) -> bool {
        json_at(pull, &["head", "ref"]).and_then(JsonValue::as_str) == Some(self.branch.as_str())
            && json_at(pull, &["head", "repo", "full_name"]).and_then(JsonValue::as_str)
                == Some(self.repository.as_str())
    }

    fn is_this(&self, pull: &JsonValue) -> bool {
        pull.get("number").and_then(JsonValue::as_i64) == Some(self.number)
            && pull.get("state").and_then(JsonValue::as_str) == Some("open")
            && json_at(pull, &["head", "sha"]).and_then(JsonValue::as_str)
                == Some(self.sha.as_str())
            && json_at(pull, &["base", "ref"]).and_then(JsonValue::as_str)
                == Some(self.base.as_str())
    }

    fn tested(&self, run: &JsonValue) -> bool {
        let Some(named) = run.get("pull_requests").and_then(JsonValue::as_array) else {
            return false;
        };
        run.get("event").and_then(JsonValue::as_str) == Some("pull_request")
            && run.get("path").and_then(JsonValue::as_str) == Some(CI_WORKFLOW_PATH)
            && run.get("head_sha").and_then(JsonValue::as_str) == Some(self.sha.as_str())
            && run.get("head_branch").and_then(JsonValue::as_str) == Some(self.branch.as_str())
            && json_at(run, &["head_repository", "full_name"]).and_then(JsonValue::as_str)
                == Some(self.repository.as_str())
            && named.iter().any(|pr| {
                pr.get("number").and_then(JsonValue::as_i64) == Some(self.number)
                    && json_at(pr, &["base", "ref"]).and_then(JsonValue::as_str)
                        == Some(self.base.as_str())
            })
    }
}

fn parse_rows(text: Option<&str>) -> Option<Vec<JsonValue>> {
    let pages = parse_json_stream(text?)?;
    let mut items = Vec::new();
    for page in pages {
        let JsonValue::Array(arr) = page else {
            return None;
        };
        items.extend(arr);
    }
    Some(items)
}

fn parse_newest_page(text: &str) -> Option<(Vec<JsonValue>, bool)> {
    let mut pages = parse_json_stream(text)?;
    if pages.len() != 1 {
        return None;
    }
    let page = pages.pop()?;
    let runs = page.get("workflow_runs")?.as_array()?.to_vec();
    let total = page.get("total_count")?.as_u64()?;
    let total_usize = usize::try_from(total).ok()?;
    if total_usize < runs.len() {
        return None;
    }
    let whole = total_usize == runs.len();
    Some((runs, whole))
}

fn newest_run<'a>(runs: &'a [&'a JsonValue]) -> Option<&'a JsonValue> {
    runs.iter().copied().max_by(|a, b| {
        let ka = (
            a.get("created_at")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
            a.get("id").map(JsonValue::to_json).unwrap_or_default(),
        );
        let kb = (
            b.get("created_at")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
            b.get("id").map(JsonValue::to_json).unwrap_or_default(),
        );
        ka.cmp(&kb)
    })
}

fn stacked_message(target: &str, default: &str, beside: Option<i64>) -> String {
    let wrong = format!(
        "the pull request targets `{target}`, not the default branch `{default}`, and the method judges a change against `{default}`"
    );
    if let Some(num) = beside {
        format!(
            "{wrong}. #{num}, from the same branch, already targets `{default}`, so the owner merges or closes this one. If it is merged, its commits are on `{target}` and the owner merges #{num} to bring them to `{default}`; if it is closed, the owner merges #{num}. The merge job leaves #{num} to the owner either way, since its branch has had a pull request against another base"
        )
    } else {
        format!(
            "{wrong}. Change its target to `{default}` on the pull request's page on the forge, which keeps it open; the owner then merges it. The change of target starts no ci run; once it targets `{default}`, a new commit on its branch starts one. If it is already closed, open a new pull request from its branch against `{default}`"
        )
    }
}

fn collect_pr_doubts(pull: &PullSpec, pulls: &[JsonValue], doubts: &mut Vec<ForgeDoubt>) {
    let twins: Vec<&JsonValue> = pulls.iter().filter(|p| pull.is_twin(p)).collect();
    if !twins.iter().any(|t| pull.is_this(t)) {
        let this = twins
            .iter()
            .copied()
            .find(|t| t.get("number").and_then(JsonValue::as_i64) == Some(pull.number));
        let this_base = this.and_then(|t| json_at(t, &["base", "ref"]).and_then(JsonValue::as_str));
        let this_open =
            this.and_then(|t| t.get("state").and_then(JsonValue::as_str)) == Some("open");
        if this_open
            && let Some(base) = this_base
            && base != pull.base
        {
            let beside = twins.iter().find_map(|t| {
                let open = t.get("state").and_then(JsonValue::as_str) == Some("open");
                let same_base = json_at(t, &["base", "ref"]).and_then(JsonValue::as_str)
                    == Some(pull.base.as_str());
                if open && same_base {
                    t.get("number").and_then(JsonValue::as_i64)
                } else {
                    None
                }
            });
            doubts.push(ForgeDoubt {
                code: "target",
                text: stacked_message(base, &pull.base, beside),
                owner: true,
            });
        } else {
            doubts.push(ForgeDoubt {
                code: "moved",
                text: format!("it is not open on {} against `{}`", pull.sha, pull.base),
                owner: false,
            });
        }
    }
    for twin in &twins {
        let base = json_at(twin, &["base", "ref"]).and_then(JsonValue::as_str);
        let num = twin.get("number").and_then(JsonValue::as_i64);
        if base != Some(pull.base.as_str()) && num != Some(pull.number) {
            let num_s = num.map_or_else(|| String::from("?"), |n| n.to_string());
            let base_s = base.unwrap_or("None");
            doubts.push(ForgeDoubt {
                code: "twin",
                text: format!(
                    "#{num_s} is a pull request from `{}` against `{base_s}`, so ci on this commit may have run against that branch",
                    pull.branch
                ),
                owner: true,
            });
        }
    }
}

#[must_use]
pub fn evaluate_forge_ci(
    pull: &PullSpec,
    runs_text: &str,
    pulls_text: Option<&str>,
    events_text: Option<&str>,
) -> Vec<ForgeDoubt> {
    let (Some(pulls), Some(events), Some((runs, whole))) = (
        parse_rows(pulls_text),
        parse_rows(events_text),
        parse_newest_page(runs_text),
    ) else {
        return vec![ForgeDoubt {
            code: "unreadable",
            text: String::from(FORGE_UNREADABLE),
            owner: false,
        }];
    };
    if !whole || pulls.len() >= FORGE_PAGE_LIMIT {
        return vec![ForgeDoubt {
            code: "unreadable",
            text: String::from(FORGE_UNREADABLE),
            owner: false,
        }];
    }
    let mut doubts = Vec::new();
    collect_pr_doubts(pull, &pulls, &mut doubts);
    let retargeted = events.iter().any(|ev| {
        matches!(
            ev.get("event").and_then(JsonValue::as_str),
            Some("base_ref_changed" | "automatic_base_change_succeeded")
        )
    });
    if retargeted {
        doubts.push(ForgeDoubt {
            code: "retargeted",
            text: String::from(
                "its base branch was changed, so ci may have run against the earlier one; the owner merges this one, and a new commit on its branch starts a ci run against the branch it targets now",
            ),
            owner: true,
        });
    }
    let counted: Vec<&JsonValue> = runs.iter().filter(|r| pull.tested(r)).collect();
    if counted.is_empty() {
        let finished = runs
            .iter()
            .any(|r| r.get("status").and_then(JsonValue::as_str) == Some("completed"));
        doubts.push(ForgeDoubt {
            code: "unnamed",
            text: format!(
                "no ci run on {} names it against `{}`; while it targets `{}`, a new commit on its branch starts one, and the merge job judges it again when that run is green",
                pull.sha, pull.base, pull.base
            ),
            owner: finished,
        });
    } else if let Some(top) = newest_run(&counted)
        && (top.get("status").and_then(JsonValue::as_str) != Some("completed")
            || top.get("conclusion").and_then(JsonValue::as_str) != Some("success"))
    {
        doubts.push(ForgeDoubt {
            code: "ci",
            text: format!("ci is not green on {}", pull.sha),
            owner: false,
        });
    }
    doubts
}

#[must_use]
pub fn format_forge_ci_report(pull: &PullSpec, owners: &[ForgeDoubt]) -> String {
    let mut rows = String::new();
    for doubt in owners {
        let _ = writeln!(rows, "- `{}`: {}", doubt.code, doubt.text);
    }
    let short_sha: String = pull.sha.chars().take(12).collect();
    format!(
        "{FORGE_MARKER}\n**{FORGE_OWNER}** at `{short_sha}`. The merge job leaves this pull request to the owner:\n\n{rows}"
    )
}

fn commit_distance(root: &Path, sha: &str, tip: &str) -> Option<usize> {
    if !is_hex_commit(sha) {
        return None;
    }
    let range = format!("{sha}...{tip}");
    let out = run_git(root, &["rev-list", "--left-right", "--count", &range])?;
    let (only_sha, only_tip) = out.split_once('\t')?;
    if only_sha == "0" {
        only_tip.parse().ok()
    } else {
        None
    }
}

#[must_use]
pub fn evaluate_on_tip(
    runs_text: &str,
    root: &Path,
    tip: &str,
    repository: &str,
    deep: bool,
) -> &'static str {
    let Some((runs, whole)) = parse_newest_page(runs_text) else {
        return "red";
    };
    let mut nearest: BTreeMap<usize, Vec<&JsonValue>> = BTreeMap::new();
    for run in &runs {
        if json_at(run, &["head_repository", "full_name"]).and_then(JsonValue::as_str)
            != Some(repository)
        {
            continue;
        }
        if run.get("status").and_then(JsonValue::as_str) != Some("completed") {
            continue;
        }
        let conclusion = run.get("conclusion").and_then(JsonValue::as_str);
        if matches!(conclusion, Some("cancelled" | "skipped")) {
            continue;
        }
        let Some(event) = run.get("event").and_then(JsonValue::as_str) else {
            continue;
        };
        let event_ok = if deep {
            matches!(event, "push" | "schedule" | "workflow_dispatch")
        } else {
            event == "push"
        };
        if !event_ok {
            continue;
        }
        let Some(sha) = run.get("head_sha").and_then(JsonValue::as_str) else {
            continue;
        };
        if let Some(dist) = commit_distance(root, sha, tip) {
            nearest.entry(dist).or_default().push(run);
        }
    }
    let Some((_, closest)) = nearest.iter().next() else {
        return if whole { "none" } else { "red" };
    };
    let is_green = newest_run(closest)
        .and_then(|r| r.get("conclusion"))
        .and_then(JsonValue::as_str)
        == Some("success");
    if is_green { "green" } else { "red" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeepState {
    Green,
    Red,
    Running,
}

impl DeepState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Red => "red",
            Self::Running => "running",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepRunRecord {
    pub commit: String,
    pub state: DeepState,
    pub at_iso: String,
    pub at_micros: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedCommit {
    pub commit: String,
    pub subject: String,
    pub merged: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepAnswer {
    pub runs: Option<Vec<DeepRunRecord>>,
    pub start: String,
}

#[must_use]
pub fn git_first_parent_chain(root: &Path, tip: &str, commits: &[String]) -> Vec<LandedCommit> {
    let listed = run_git(root, &["log", "--format=%H %P%x09%s", tip, "--"]).unwrap_or_default();
    parse_first_parent_log(&listed, commits)
}

fn parse_first_parent_log(listed: &str, commits: &[String]) -> Vec<LandedCommit> {
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut subjects: BTreeMap<String, String> = BTreeMap::new();
    let mut first_sha: Option<String> = None;
    for row in listed.lines() {
        let (shas_part, subject) = row.split_once('\t').unwrap_or((row, ""));
        let mut parts = shas_part.split_whitespace();
        let Some(sha) = parts.next() else {
            continue;
        };
        if first_sha.is_none() {
            first_sha = Some(sha.to_owned());
        }
        parents.insert(sha.to_owned(), parts.map(str::to_owned).collect());
        subjects.insert(sha.to_owned(), subject.to_owned());
    }
    let mut line = Vec::new();
    let mut cur = first_sha;
    while let Some(sha) = cur {
        let next = parents.get(&sha).and_then(|p| p.first()).cloned();
        line.push(sha);
        cur = next;
    }
    let mut landing: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, head_sha) in line.iter().enumerate().rev() {
        let mut stack = vec![head_sha.clone()];
        while let Some(one) = stack.pop() {
            if !landing.contains_key(&one) {
                landing.insert(one.clone(), idx);
                for p in parents.get(&one).into_iter().flatten() {
                    stack.push(p.clone());
                }
            }
        }
    }
    let line_set: BTreeSet<&str> = line.iter().map(String::as_str).collect();
    let mut merged: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for c in commits {
        if !line_set.contains(c.as_str())
            && let Some(&idx) = landing.get(c)
        {
            merged.entry(idx).or_default().insert(c.clone());
        }
    }
    line.into_iter()
        .enumerate()
        .map(|(idx, sha)| LandedCommit {
            subject: subjects.get(&sha).cloned().unwrap_or_default(),
            merged: merged.remove(&idx).unwrap_or_default(),
            commit: sha,
        })
        .collect()
}

fn parse_deep_runs(items: &[JsonValue], repository: &str) -> Option<Vec<DeepRunRecord>> {
    let mut found = Vec::new();
    for item in items {
        if json_at(item, &["head_repository", "full_name"]).and_then(JsonValue::as_str)
            != Some(repository)
        {
            continue;
        }
        let Some(event) = item.get("event").and_then(JsonValue::as_str) else {
            continue;
        };
        if !matches!(event, "push" | "schedule" | "workflow_dispatch") {
            continue;
        }
        let state = if item.get("status").and_then(JsonValue::as_str) == Some("completed") {
            match item.get("conclusion").and_then(JsonValue::as_str) {
                Some("cancelled" | "skipped") => None,
                Some("success") => Some(DeepState::Green),
                _ => Some(DeepState::Red),
            }
        } else {
            Some(DeepState::Running)
        };
        let Some(state) = state else {
            continue;
        };
        let Some(sha) = item.get("head_sha").and_then(JsonValue::as_str) else {
            continue;
        };
        if !is_hex_commit(sha) {
            continue;
        }
        let at_iso = item.get("created_at").and_then(JsonValue::as_str)?;
        let at_micros = parse_iso_instant_micros(at_iso)?;
        let url = item
            .get("html_url")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control()))
            .map_or_else(
                || {
                    let id_str = item
                        .get("id")
                        .and_then(|v| {
                            v.as_i64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(str::to_owned))
                        })
                        .unwrap_or_else(|| String::from("?"));
                    format!("run {id_str}")
                },
                str::to_owned,
            );
        found.push(DeepRunRecord {
            commit: sha.to_owned(),
            state,
            at_iso: at_iso.to_owned(),
            at_micros,
            name: url,
        });
    }
    Some(found)
}

fn deciders_map<'a>(
    line: &[LandedCommit],
    runs: &'a [DeepRunRecord],
) -> BTreeMap<usize, &'a DeepRunRecord> {
    let places: BTreeMap<&str, usize> = line
        .iter()
        .enumerate()
        .map(|(i, l)| (l.commit.as_str(), i))
        .collect();
    let mut off: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, l) in line.iter().enumerate() {
        for m in &l.merged {
            off.insert(m.as_str(), i);
        }
    }
    let mut finished: Vec<&DeepRunRecord> = runs
        .iter()
        .filter(|r| r.state != DeepState::Running)
        .collect();
    finished.sort_by(|a, b| {
        (a.at_micros, a.state == DeepState::Red, a.name.as_str()).cmp(&(
            b.at_micros,
            b.state == DeepState::Red,
            b.name.as_str(),
        ))
    });
    let mut out = BTreeMap::new();
    for run in &finished {
        if run.state == DeepState::Red
            && let Some(&idx) = off.get(run.commit.as_str())
        {
            out.insert(idx, *run);
        }
    }
    for run in &finished {
        if let Some(&idx) = places.get(run.commit.as_str()) {
            out.insert(idx, *run);
        }
    }
    out
}

fn deep_reading<'a>(
    line: &[LandedCommit],
    runs: &'a [DeepRunRecord],
) -> (usize, Option<&'a DeepRunRecord>, Option<&'a DeepRunRecord>) {
    let places: BTreeMap<&str, usize> = line
        .iter()
        .enumerate()
        .map(|(i, l)| (l.commit.as_str(), i))
        .collect();
    let decided_map = deciders_map(line, runs);
    let nearest = decided_map.keys().next().copied().unwrap_or(line.len());
    let winner = decided_map.get(&nearest).copied();
    let mut nearer: Vec<&DeepRunRecord> = runs
        .iter()
        .filter(|r| {
            r.state == DeepState::Running
                && places.get(r.commit.as_str()).copied().unwrap_or(nearest) < nearest
        })
        .collect();
    nearer.sort_by(|a, b| (a.at_micros, a.name.as_str()).cmp(&(b.at_micros, b.name.as_str())));
    (nearest, winner, nearer.first().copied())
}

#[must_use]
pub fn build_deep_answer(
    runs_text: &str,
    root: &Path,
    tip: &str,
    repository: &str,
    extra_commits: &[String],
) -> (Vec<LandedCommit>, DeepAnswer) {
    let page = parse_newest_page(runs_text);
    let found = page
        .as_ref()
        .and_then(|(items, _)| parse_deep_runs(items, repository));
    let mut seen: Vec<String> = found
        .as_ref()
        .map(|list| list.iter().map(|r| r.commit.clone()).collect())
        .unwrap_or_default();
    seen.extend(extra_commits.iter().cloned());
    let line = git_first_parent_chain(root, tip, &seen);
    let covered = found
        .as_ref()
        .is_some_and(|list| deep_reading(&line, list).1.is_some());
    let whole = page.is_some_and(|(_, w)| w);
    let kept = if whole || covered { found } else { None };
    (
        line,
        DeepAnswer {
            runs: kept,
            start: String::from(FORGE_STARTS),
        },
    )
}

#[must_use]
pub fn asks_deep_start(line: &[LandedCommit], answer: &DeepAnswer) -> bool {
    let Some(ref runs) = answer.runs else {
        return false;
    };
    let (nearest, _decider, ender) = deep_reading(line, runs);
    nearest > 0 && ender.is_none()
}

#[must_use]
pub fn format_deep_answer_json(answer: &DeepAnswer) -> String {
    let runs_val = match &answer.runs {
        None => JsonValue::Null,
        Some(list) => JsonValue::Array(
            list.iter()
                .map(|r| {
                    JsonValue::Object(vec![
                        (String::from("commit"), JsonValue::Str(r.commit.clone())),
                        (
                            String::from("state"),
                            JsonValue::Str(String::from(r.state.as_str())),
                        ),
                        (String::from("at"), JsonValue::Str(r.at_iso.clone())),
                        (String::from("name"), JsonValue::Str(r.name.clone())),
                    ])
                })
                .collect(),
        ),
    };
    let obj = JsonValue::Object(vec![
        (String::from("runs"), runs_val),
        (String::from("start"), JsonValue::Str(answer.start.clone())),
    ]);
    format!("{}\n", to_json_pretty(&obj))
}

#[must_use]
pub fn format_speaks(
    line: &[LandedCommit],
    answer: &DeepAnswer,
    sha: &str,
    state: DeepState,
) -> String {
    let short: String = sha.chars().take(12).collect();
    let head = format!("deep: {} at `{short}`.", state.as_str());
    let Some(ref runs) = answer.runs else {
        return format!(
            "{head} The forge's answer could not be read, so which merges of the default branch it speaks for is not known.\n"
        );
    };
    let start_idx = line.iter().position(|l| l.commit == sha).or_else(|| {
        if state == DeepState::Red {
            line.iter().position(|l| l.merged.contains(sha))
        } else {
            None
        }
    });
    let mut rows = String::new();
    if let Some(start) = start_idx {
        let decided = deciders_map(line, runs);
        let end = decided
            .iter()
            .filter(|(i, d)| **i > start && d.state == DeepState::Green)
            .map(|(i, _)| *i)
            .min()
            .unwrap_or(line.len());
        for merge in &line[start..end] {
            let mshort: String = merge.commit.chars().take(12).collect();
            let _ = writeln!(rows, "- `{mshort}` {}", merge.subject);
        }
    }
    format!("{head} The merges of the default branch it speaks for:\n{rows}")
}

// --- Forge Runs: `loop` subcommand ---

fn strip_yaml_comment(text: &str) -> String {
    let mut quote: Option<char> = None;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (pos, &(byte_idx, ch)) in chars.iter().enumerate() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == '#' && (pos == 0 || chars[pos - 1].1.is_whitespace()) {
            return text[..byte_idx].trim_end().to_owned();
        }
    }
    text.trim_end().to_owned()
}

fn unquote_yaml(raw: &str) -> String {
    let cleaned = strip_yaml_comment(raw);
    let trimmed = cleaned.trim();
    if trimmed.len() > 1 {
        let bytes = trimmed.as_bytes();
        if bytes[0] == bytes[bytes.len() - 1] && matches!(bytes[0], b'\'' | b'"') {
            return trimmed[1..trimmed.len() - 1].to_owned();
        }
    }
    trimmed.to_owned()
}

#[must_use]
pub fn parse_workflow_needs(content: &str) -> BTreeMap<String, Vec<String>> {
    let lines: Vec<&str> = content.lines().collect();
    let Some(jobs_at) = lines.iter().position(|l| strip_yaml_comment(l) == "jobs:") else {
        return BTreeMap::new();
    };
    let mut collected: Vec<(String, Vec<&str>)> = Vec::new();
    let mut job_indent: Option<usize> = None;
    for &line in &lines[jobs_at + 1..] {
        let stripped = line.trim_start_matches(' ');
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        let indent = line.len() - stripped.len();
        if indent == 0 {
            break;
        }
        let target_indent = *job_indent.get_or_insert(indent);
        if indent == target_indent {
            if let Some((job_name, after)) = stripped.split_once(':')
                && is_valid_ident(job_name)
                && (after.is_empty() || after.starts_with(char::is_whitespace))
            {
                collected.push((job_name.to_owned(), Vec::new()));
            }
        } else if indent > target_indent
            && let Some(last) = collected.last_mut()
        {
            last.1.push(line);
        }
    }
    let mut dag = BTreeMap::new();
    for (job, body) in collected {
        if job == LOOP_JOB {
            continue;
        }
        let deps: Vec<String> = parse_job_needs_lines(&body)
            .into_iter()
            .filter(|d| d != LOOP_JOB)
            .collect();
        dag.insert(job, deps);
    }
    dag
}

fn parse_job_needs_lines(job_lines: &[&str]) -> Vec<String> {
    let Some(attr_indent) = job_lines
        .iter()
        .filter(|l| !strip_yaml_comment(l.trim_start_matches(' ')).is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
    else {
        return Vec::new();
    };
    for (idx, &line) in job_lines.iter().enumerate() {
        let stripped = line.trim_start_matches(' ');
        let indent = line.len() - stripped.len();
        let cleaned = strip_yaml_comment(stripped);
        if indent != attr_indent || !(cleaned == "needs:" || cleaned.starts_with("needs: ")) {
            continue;
        }
        let rhs = cleaned.split_once(':').map_or("", |(_, r)| r.trim());
        if rhs.starts_with('[') {
            let mut joined = String::from(rhs);
            for &follow in &job_lines[idx + 1..] {
                if joined.contains(']') {
                    break;
                }
                joined.push(' ');
                joined.push_str(&strip_yaml_comment(follow));
            }
            let inner = joined
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("");
            return inner
                .split(',')
                .map(|part| unquote_yaml(part.trim()))
                .filter(|s| !s.is_empty())
                .collect();
        }
        if !rhs.is_empty() {
            let val = unquote_yaml(rhs);
            return if val.is_empty() {
                Vec::new()
            } else {
                vec![val]
            };
        }
        let mut items = Vec::new();
        for &follow in &job_lines[idx + 1..] {
            let fs = follow.trim_start_matches(' ');
            let fc = strip_yaml_comment(fs);
            let fi = follow.len() - fs.len();
            if fi <= attr_indent && !fc.starts_with("- ") {
                break;
            }
            if let Some(after) = fc.strip_prefix("- ") {
                let val = unquote_yaml(after);
                if !val.is_empty() {
                    items.push(val);
                }
            }
        }
        return items;
    }
    Vec::new()
}

#[must_use]
pub fn topological_sort(dag: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    for (job, deps) in dag {
        let count = deps.iter().filter(|d| dag.contains_key(d.as_str())).count();
        indegree.insert(job.as_str(), count);
    }
    let mut ready: VecDeque<&str> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&j, _)| j)
        .collect();
    let mut order = Vec::with_capacity(dag.len());
    while let Some(cur) = ready.pop_front() {
        order.push(cur.to_owned());
        for (job, deps) in dag {
            if deps.iter().any(|d| d == cur)
                && let Some(deg) = indegree.get_mut(job.as_str())
            {
                *deg -= 1;
                if *deg == 0 {
                    ready.push_back(job.as_str());
                }
            }
        }
    }
    (order.len() == dag.len()).then_some(order)
}

#[derive(Debug, Clone)]
pub struct JobSpan {
    pub name: String,
    pub wf_job: String,
    pub created_at: Option<i64>,
    pub started_at: i64,
    pub completed_at: i64,
    pub seconds: f64,
    pub wait: f64,
}

#[derive(Debug, Clone)]
pub struct ForgeLoopOptions {
    pub root: PathBuf,
    pub workflow: PathBuf,
    pub jobs_status: i32,
    pub artifacts: Option<PathBuf>,
    pub place: String,
    pub report: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ForgeLoopOutcome {
    pub exit_code: i32,
    pub lines: Vec<String>,
}

fn map_workflow_job(name: &str, dag: &BTreeMap<String, Vec<String>>) -> Option<String> {
    if name == LOOP_JOB || name.starts_with(&format!("{LOOP_JOB} (")) {
        return None;
    }
    if dag.contains_key(name) {
        return Some(name.to_owned());
    }
    let (prefix, _) = name.split_once(" (")?;
    dag.contains_key(prefix).then(|| prefix.to_owned())
}

fn parse_loop_spans(
    jobs_text: &str,
    jobs_status: i32,
    dag: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<JobSpan>, String> {
    if jobs_status != 0 {
        return Err(format!("gh exited {jobs_status}"));
    }
    if jobs_text.trim().is_empty() {
        return Err(String::from("jobs JSON is empty"));
    }
    let Some(pages) = parse_json_stream(jobs_text) else {
        return Err(String::from("jobs JSON is malformed"));
    };
    let mut jobs = Vec::new();
    let mut total_count: Option<usize> = None;
    for page in pages {
        if page.as_object().is_none() {
            return Err(String::from("jobs JSON is malformed"));
        }
        let Some(page_jobs) = page.get("jobs").and_then(JsonValue::as_array) else {
            return Err(String::from("jobs JSON has no jobs list"));
        };
        jobs.extend(page_jobs.iter().cloned());
        if let Some(tc) = page.get("total_count").and_then(JsonValue::as_u64) {
            total_count = usize::try_from(tc).ok();
        }
    }
    if let Some(tc) = total_count
        && jobs.len() < tc
    {
        return Err(format!("jobs JSON is truncated ({} of {tc})", jobs.len()));
    }
    let mut spans = Vec::new();
    for entry in &jobs {
        let Some(name) = entry.get("name").and_then(JsonValue::as_str) else {
            continue;
        };
        let Some(wf_job) = map_workflow_job(name, dag) else {
            continue;
        };
        let status = entry.get("status").and_then(JsonValue::as_str);
        let conclusion = entry.get("conclusion").and_then(JsonValue::as_str);
        if matches!(status, Some("queued" | "waiting" | "pending" | "requested"))
            || matches!(conclusion, Some("cancelled" | "skipped"))
        {
            continue;
        }
        let start = entry
            .get("started_at")
            .and_then(JsonValue::as_str)
            .and_then(parse_iso_instant_micros);
        let end = entry
            .get("completed_at")
            .and_then(JsonValue::as_str)
            .and_then(parse_iso_instant_micros);
        let (Some(start), Some(end)) = (start, end) else {
            return Err(format!("job '{name}' has missing timestamps"));
        };
        if end < start {
            return Err(format!("job '{name}' completed before it started"));
        }
        let created = entry
            .get("created_at")
            .and_then(JsonValue::as_str)
            .and_then(parse_iso_instant_micros);
        #[allow(clippy::cast_precision_loss)]
        let seconds = (end - start) as f64 / 1_000_000.0;
        spans.push(JobSpan {
            name: name.to_owned(),
            wf_job,
            created_at: created,
            started_at: start,
            completed_at: end,
            seconds,
            wait: 0.0,
        });
    }
    if spans.is_empty() {
        return Err(String::from("no completed jobs found"));
    }
    Ok(spans)
}

fn assign_span_waits(spans: &mut [JobSpan], dag: &BTreeMap<String, Vec<String>>) {
    let mut by_wf: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for s in spans.iter() {
        by_wf
            .entry(s.wf_job.clone())
            .or_default()
            .push(s.completed_at);
    }
    let earliest_created = spans
        .iter()
        .filter_map(|s| s.created_at)
        .min()
        .or_else(|| spans.iter().map(|s| s.started_at).min())
        .unwrap_or(0);
    for span in spans.iter_mut() {
        let dep_max = dag.get(&span.wf_job).and_then(|deps| {
            deps.iter()
                .filter_map(|d| by_wf.get(d))
                .flatten()
                .copied()
                .max()
        });
        let ready_at = dep_max.or(span.created_at).unwrap_or(earliest_created);
        #[allow(clippy::cast_precision_loss)]
        let wait = ((span.started_at - ready_at) as f64 / 1_000_000.0).max(0.0);
        span.wait = wait;
    }
}

fn compute_critical_path(
    spans: &[JobSpan],
    dag: &BTreeMap<String, Vec<String>>,
    order: &[String],
) -> (f64, Vec<JobSpan>) {
    let mut by_wf: BTreeMap<&str, Vec<&JobSpan>> = BTreeMap::new();
    for s in spans {
        by_wf.entry(s.wf_job.as_str()).or_default().push(s);
    }
    let mut end_time: BTreeMap<&str, f64> = BTreeMap::new();
    let mut paths: BTreeMap<&str, Vec<JobSpan>> = BTreeMap::new();
    for wf_job in order {
        let deps = dag.get(wf_job.as_str()).map_or(&[][..], Vec::as_slice);
        let best_dep = deps
            .iter()
            .filter_map(|d| end_time.get(d.as_str()).map(|&t| (d.as_str(), t)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let (base_t, base_path) = match best_dep {
            Some((dep, t)) => (t, paths.get(dep).cloned().unwrap_or_default()),
            None => (0.0, Vec::new()),
        };
        if let Some(job_spans) = by_wf.get(wf_job.as_str())
            && let Some(slowest) = job_spans
                .iter()
                .copied()
                .max_by(|a, b| a.seconds.total_cmp(&b.seconds))
        {
            end_time.insert(wf_job.as_str(), base_t + slowest.seconds);
            let mut next_path = base_path;
            next_path.push(slowest.clone());
            paths.insert(wf_job.as_str(), next_path);
        } else {
            end_time.insert(wf_job.as_str(), base_t);
            paths.insert(wf_job.as_str(), base_path);
        }
    }
    let Some((&best_job, &raw_wp)) = end_time.iter().max_by(|a, b| a.1.total_cmp(b.1)) else {
        return (0.0, Vec::new());
    };
    (raw_wp, paths.remove(best_job).unwrap_or_default())
}

fn collect_artifact_gates(artifacts_dir: Option<&Path>) -> Vec<(String, f64, bool)> {
    let Some(dir) = artifacts_dir else {
        return Vec::new();
    };
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_files_named(dir, "timing.jsonl", &mut files);
    files.sort();
    let mut gates: BTreeMap<String, (f64, bool)> = BTreeMap::new();
    for path in files {
        for rec in read_jsonl(&path) {
            if rec.get("kind").is_some() {
                continue;
            }
            let Some(key) = rec.get("key").and_then(JsonValue::as_str) else {
                continue;
            };
            let Some(sec) = rec.get("seconds").and_then(JsonValue::as_f64) else {
                continue;
            };
            if !sec.is_finite() || sec < 0.0 {
                continue;
            }
            let green = matches!(
                rec.get("status").and_then(JsonValue::as_str),
                Some("green" | "unbounded")
            );
            gates
                .entry(key.to_owned())
                .and_modify(|(prev_s, prev_g)| {
                    *prev_s = prev_s.max(sec);
                    *prev_g = *prev_g && green;
                })
                .or_insert((sec, green));
        }
    }
    gates.into_iter().map(|(k, (s, g))| (k, s, g)).collect()
}

fn collect_files_named(dir: &Path, target_name: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_named(&path, target_name, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            out.push(path);
        }
    }
}

struct LoopRecordParams<'a> {
    opts: &'a ForgeLoopOptions,
    spans: &'a [JobSpan],
    artifact_gates: &'a [(String, f64, bool)],
    raw_wp: Option<f64>,
    wall_wait: f64,
    max_wait: f64,
    budget: Option<f64>,
    judgement: &'a str,
    reason: Option<&'a str>,
    unread_detail: Option<&'a str>,
    exit_code: i32,
    run_id: &'a str,
    tree: &'a str,
}

fn write_loop_records(rep: &Path, params: &LoopRecordParams<'_>) {
    let rep_path = params.opts.root.join(rep);
    for span in params.spans {
        let rec = JsonValue::Object(vec![
            (String::from("kind"), JsonValue::Str(String::from("wait"))),
            (String::from("job"), JsonValue::Str(span.name.clone())),
            (
                String::from("workflow_job"),
                JsonValue::Str(span.wf_job.clone()),
            ),
            (String::from("seconds"), json_f64(span.seconds)),
            (String::from("wait"), json_f64(span.wait)),
            (
                String::from("run"),
                JsonValue::Str(params.run_id.to_owned()),
            ),
            (String::from("tree"), JsonValue::Str(params.tree.to_owned())),
        ]);
        let _ = append_jsonl(&rep_path, &rec);
    }
    for (name, sec, green) in params.artifact_gates {
        let rec = JsonValue::Object(vec![
            (String::from("key"), JsonValue::Str(name.clone())),
            (String::from("seconds"), json_f64(*sec)),
            (
                String::from("status"),
                JsonValue::Str(String::from(if *green { "green" } else { "red" })),
            ),
            (
                String::from("run"),
                JsonValue::Str(params.run_id.to_owned()),
            ),
            (String::from("tree"), JsonValue::Str(params.tree.to_owned())),
        ]);
        let _ = append_jsonl(&rep_path, &rec);
    }
    let mut tier_fields = vec![
        (String::from("kind"), JsonValue::Str(String::from("tier"))),
        (String::from("tier"), JsonValue::Str(String::from(LOOP_JOB))),
        (
            String::from("place"),
            JsonValue::Str(params.opts.place.clone()),
        ),
        (
            String::from("gates"),
            JsonValue::Array(
                params
                    .artifact_gates
                    .iter()
                    .map(|(n, _, _)| JsonValue::Str(n.clone()))
                    .collect(),
            ),
        ),
        (
            String::from("seconds"),
            json_f64(params.raw_wp.unwrap_or(0.0)),
        ),
        (String::from("runner_wait"), json_f64(params.wall_wait)),
        (String::from("max_wait"), json_f64(params.max_wait)),
        (
            String::from("status"),
            JsonValue::Str(String::from(if params.exit_code == 0 {
                "green"
            } else {
                "red"
            })),
        ),
        (
            String::from("budget"),
            params.budget.map_or(JsonValue::Null, json_f64),
        ),
        (
            String::from("judgement"),
            JsonValue::Str(params.judgement.to_owned()),
        ),
    ];
    if let Some(r) = params.reason {
        tier_fields.push((String::from("reason"), JsonValue::Str(r.to_owned())));
    }
    if let Some(detail) = params.unread_detail {
        tier_fields.push((String::from("missing"), JsonValue::Str(detail.to_owned())));
    }
    tier_fields.push((
        String::from("run"),
        JsonValue::Str(params.run_id.to_owned()),
    ));
    tier_fields.push((String::from("tree"), JsonValue::Str(params.tree.to_owned())));
    let _ = append_jsonl(&rep_path, &JsonValue::Object(tier_fields));
}

struct LoopVerdict {
    judgement: &'static str,
    reason: Option<&'static str>,
    annotation: bool,
    exit_code: i32,
    message: String,
}

fn judge_loop_reading(
    budget: Option<f64>,
    raw_wp: Option<f64>,
    unread_detail: Option<&str>,
    work_path: &str,
    place: &str,
) -> LoopVerdict {
    match (budget, raw_wp) {
        (None, _) => LoopVerdict {
            judgement: "not judged",
            reason: Some("no budget is declared"),
            annotation: true,
            exit_code: 0,
            message: String::from("loop: not judged: no budget is declared"),
        },
        (Some(b), None) => {
            let detail = unread_detail.unwrap_or("unknown");
            LoopVerdict {
                judgement: "not judged",
                reason: Some("the run's times could not be read"),
                annotation: true,
                exit_code: 0,
                message: format!(
                    "loop: not judged: the run's times could not be read ({detail}; budget {}s)",
                    format_compact_f64(b)
                ),
            }
        }
        (Some(b), Some(sec)) if sec <= b => LoopVerdict {
            judgement: "within",
            reason: None,
            annotation: false,
            exit_code: 0,
            message: format!("loop: within: {sec:.1}s of {}s", format_compact_f64(b)),
        },
        (Some(b), Some(sec)) => {
            let is_pr = place == "pull-request";
            let wp_tail = if work_path.is_empty() {
                String::new()
            } else {
                format!("; {work_path}")
            };
            LoopVerdict {
                judgement: "over",
                reason: None,
                annotation: !is_pr,
                exit_code: i32::from(is_pr),
                message: format!(
                    "loop: over: {sec:.1}s of {}s{wp_tail}",
                    format_compact_f64(b)
                ),
            }
        }
    }
}

#[must_use]
pub fn evaluate_forge_loop(opts: &ForgeLoopOptions, jobs_text: Option<&str>) -> ForgeLoopOutcome {
    let mut lines = Vec::new();
    let run_id = env_non_empty_or(RUN_ENV, NO_RUN);
    let tree = tree_id(&opts.root);
    let (_, thresholds_text) = load_thresholds_text(&opts.root, Path::new(THRESHOLDS_PATH));
    let budget = read_loop_ceiling(&thresholds_text, false);
    let artifact_gates = collect_artifact_gates(opts.artifacts.as_deref());
    let wf_text = fs::read_to_string(&opts.workflow).ok();
    let resolved = match (wf_text, jobs_text) {
        (None, _) => Err(format!(
            "workflow {} could not be read",
            opts.workflow.display()
        )),
        (Some(_), None) => Err(String::from("jobs input could not be read")),
        (Some(wf), Some(jt)) => {
            let dag = parse_workflow_needs(&wf);
            match topological_sort(&dag) {
                None => Err(String::from("workflow needs graph has a cycle")),
                Some(order) => parse_loop_spans(jt, opts.jobs_status, &dag).map(|mut spans| {
                    assign_span_waits(&mut spans, &dag);
                    (dag, order, spans)
                }),
            }
        }
    };
    let (spans, raw_wp, wall_wait, max_wait, work_path, unread_detail) = match resolved {
        Ok((dag, order, spans)) => {
            let (raw_wp, path_spans) = compute_critical_path(&spans, &dag, &order);
            let start_anchor = spans
                .iter()
                .map(|s| s.created_at.unwrap_or(s.started_at))
                .min()
                .unwrap_or(0);
            let end_anchor = spans.iter().map(|s| s.completed_at).max().unwrap_or(0);
            #[allow(clippy::cast_precision_loss)]
            let run_wall = ((end_anchor - start_anchor) as f64 / 1_000_000.0).max(0.0);
            let wall_wait = (run_wall - raw_wp).max(0.0);
            let max_wait = spans.iter().map(|s| s.wait).fold(0.0_f64, f64::max);
            if run_wall > 0.0 && max_wait > WAIT_THRESHOLD * run_wall {
                lines.push(format!(
                    "loop: runner wait: {max_wait:.1}s max ({wall_wait:.1}s across {run_wall:.1}s run, not judged)"
                ));
            }
            let chain: Vec<String> = path_spans
                .iter()
                .map(|s| format!("{} ({:.1}s)", s.name, s.seconds))
                .collect();
            let wp_str = format!("work path: {}", chain.join(" -> "));
            (spans, Some(raw_wp), wall_wait, max_wait, wp_str, None)
        }
        Err(detail) => (Vec::new(), None, 0.0, 0.0, String::new(), Some(detail)),
    };
    let verdict = judge_loop_reading(
        budget,
        raw_wp,
        unread_detail.as_deref(),
        &work_path,
        &opts.place,
    );
    if verdict.annotation {
        lines.push(format!("::warning title=ratchet-loop::{}", verdict.message));
    }
    lines.push(verdict.message);
    if let Some(ref rep) = opts.report {
        write_loop_records(
            rep,
            &LoopRecordParams {
                opts,
                spans: &spans,
                artifact_gates: &artifact_gates,
                raw_wp,
                wall_wait,
                max_wait,
                budget,
                judgement: verdict.judgement,
                reason: verdict.reason,
                unread_detail: unread_detail.as_deref(),
                exit_code: verdict.exit_code,
                run_id: &run_id,
                tree: &tree,
            },
        );
    }
    ForgeLoopOutcome {
        exit_code: verdict.exit_code,
        lines,
    }
}

// ============================================================================
// 4. ALREADY PROVEN (`ratchet ci already-proven`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeHead {
    pub base: String,
    pub head: String,
    pub tree: String,
    pub head_tree: String,
}

fn resolve_merge_head(
    root: &Path,
    tree: String,
    parents: &[&str],
    pr_head: Option<&str>,
) -> Result<MergeHead, String> {
    if parents.len() == 1
        && is_hex_commit(parents[0])
        && let Some(pr_sha) = pr_head
    {
        if !is_hex_commit(pr_sha) {
            return Err(String::from("invalid --head commit"));
        }
        return Ok(MergeHead {
            base: parents[0].to_owned(),
            head: pr_sha.to_owned(),
            tree: tree.clone(),
            head_tree: tree,
        });
    }
    if parents.len() != 2 || !parents.iter().all(|s| is_hex_commit(s)) {
        return Err(String::from("HEAD does not have exactly 2 parents"));
    }
    let head_tree_spec = format!("{}^{{tree}}", parents[1]);
    let Some(head_tree) = run_git(root, &["rev-parse", "--verify", &head_tree_spec]) else {
        return Err(String::from("HEAD tree could not be read from git"));
    };
    Ok(MergeHead {
        base: parents[0].to_owned(),
        head: parents[1].to_owned(),
        tree,
        head_tree,
    })
}

/// # Errors
/// Returns an error description if HEAD is not a valid merge/squash commit.
pub fn read_merge_head(root: &Path, pr_head: Option<&str>) -> Result<MergeHead, String> {
    let Some(raw) = run_git(root, &["show", "-s", "--format=%T%n%P", "HEAD"]) else {
        return Err(String::from("HEAD could not be read from git"));
    };
    let mut lines = raw.lines();
    let tree = lines.next().unwrap_or_default().trim().to_owned();
    let parents: Vec<&str> = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    resolve_merge_head(root, tree, &parents, pr_head)
}

fn append_kv_output(path: Option<&Path>, key: &str, value: &str) {
    let Some(path) = path else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{key}={value}");
    }
}

pub fn record_already_proven(root: &Path, out: &Path, pr_head: Option<&str>) {
    let Ok(head) = read_merge_head(root, pr_head) else {
        return;
    };
    let payload = JsonValue::Object(vec![
        (String::from("schema"), JsonValue::U64(PROVEN_SCHEMA)),
        (String::from("base"), JsonValue::Str(head.base)),
        (String::from("head"), JsonValue::Str(head.head)),
        (String::from("tree"), JsonValue::Str(head.tree)),
    ]);
    let _ = atomic_write(out, &format!("{}\n", payload.to_json()));
}

#[derive(Debug, Clone)]
pub struct AlreadyProvenSelectOptions {
    pub root: PathBuf,
    pub repository: String,
    pub base_branch: String,
    pub attempt: String,
    pub max_age: f64,
    pub now: Option<String>,
    pub head: Option<String>,
    pub output: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct AlreadyProvenJudgeOptions {
    pub root: PathBuf,
    pub repository: String,
    pub attempt: String,
    pub run_path: PathBuf,
    pub proven_path: PathBuf,
    pub timings_dir: PathBuf,
    pub head: Option<String>,
    pub max_age: f64,
    pub now: Option<String>,
    pub output: Option<PathBuf>,
}

fn preflight_proven(
    root: &Path,
    attempt: &str,
    now_raw: Option<&str>,
    max_age: f64,
    pr_head: Option<&str>,
) -> Result<(MergeHead, i64), String> {
    let trimmed = attempt.trim();
    if trimmed.is_empty()
        || !trimmed.bytes().all(|b| b.is_ascii_digit())
        || trimmed.parse::<u64>().ok() != Some(1)
    {
        return Err(String::from("attempt is not 1"));
    }
    let now_micros = match now_raw {
        None => now_epoch_micros(),
        Some(raw) => {
            parse_iso_instant_micros(raw).ok_or_else(|| String::from("invalid --now timestamp"))?
        }
    };
    if !max_age.is_finite() || max_age < 0.0 {
        return Err(String::from("invalid --max-age"));
    }
    let head = read_merge_head(root, pr_head)?;
    if head.tree != head.head_tree {
        return Err(String::from("HEAD tree differs from PR head tree"));
    }
    Ok((head, now_micros))
}

fn run_timestamp_micros(run: &JsonValue) -> Option<(i64, i64)> {
    let created = run
        .get("created_at")
        .and_then(JsonValue::as_str)
        .and_then(parse_iso_instant_micros)?;
    match run.get("run_started_at") {
        None | Some(JsonValue::Null) => Some((created, created)),
        Some(other) => {
            let started = other.as_str().and_then(parse_iso_instant_micros)?;
            Some((created.min(started), created))
        }
    }
}

fn within_age_window(ts_micros: i64, now_micros: i64, max_age: f64) -> bool {
    #[allow(clippy::cast_precision_loss)]
    let age_secs = (now_micros - ts_micros) as f64 / 1_000_000.0;
    (-FUTURE_SKEW_SECS..=max_age).contains(&age_secs)
}

fn run_matches_common(run: &JsonValue, repository: &str, head_sha: &str) -> Option<u64> {
    let run_id = run.get("id").and_then(JsonValue::as_u64)?;
    let ok = run_id > 0
        && json_at(run, &["repository", "full_name"]).and_then(JsonValue::as_str)
            == Some(repository)
        && run.get("path").and_then(JsonValue::as_str) == Some(CI_WORKFLOW_PATH)
        && run.get("event").and_then(JsonValue::as_str) == Some("pull_request")
        && run.get("status").and_then(JsonValue::as_str) == Some("completed")
        && run.get("conclusion").and_then(JsonValue::as_str) == Some("success")
        && run.get("head_sha").and_then(JsonValue::as_str) == Some(head_sha);
    ok.then_some(run_id)
}

fn run_matches_branch(run: &JsonValue, base_branch: &str) -> bool {
    match run.get("pull_requests") {
        None | Some(JsonValue::Null) => true,
        Some(JsonValue::Array(prs)) if prs.is_empty() => true,
        Some(JsonValue::Array(prs)) => prs.iter().any(|pr| {
            json_at(pr, &["base", "ref"]).and_then(JsonValue::as_str) == Some(base_branch)
        }),
        Some(_) => false,
    }
}

#[must_use]
pub fn select_already_proven(opts: &AlreadyProvenSelectOptions, runs_text: Option<&str>) -> String {
    let res: Result<u64, String> = (|| {
        let (head, now_micros) = preflight_proven(
            &opts.root,
            &opts.attempt,
            opts.now.as_deref(),
            opts.max_age,
            opts.head.as_deref(),
        )?;
        let raw = runs_text.ok_or_else(|| String::from("runs input could not be read"))?;
        let parsed = parse_json(raw).map_err(|_| String::from("malformed JSON"))?;
        let runs = parsed
            .get("workflow_runs")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| String::from("workflow_runs is not a list"))?;
        let mut best: Option<(i64, u64)> = None;
        for item in runs {
            if item.as_object().is_none() {
                continue;
            }
            let Some(run_id) = run_matches_common(item, &opts.repository, &head.head) else {
                continue;
            };
            if !run_matches_branch(item, &opts.base_branch) {
                continue;
            }
            let Some((ts, created)) = run_timestamp_micros(item) else {
                continue;
            };
            if !within_age_window(ts, now_micros, opts.max_age) {
                continue;
            }
            let key = (created, run_id);
            if best.is_none_or(|b| key > b) {
                best = Some(key);
            }
        }
        best.map(|(_, id)| id)
            .ok_or_else(|| String::from("no qualifying pull_request run found"))
    })();
    match res {
        Ok(id) => {
            append_kv_output(opts.output.as_deref(), "run_id", &id.to_string());
            format!("already_proven: candidate {id}")
        }
        Err(reason) => {
            append_kv_output(opts.output.as_deref(), "run_id", "");
            format!("already_proven: run: {reason}")
        }
    }
}

fn parse_jsonl_strict(path: &Path) -> Result<Vec<JsonValue>, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("timing.jsonl");
    let raw = fs::read_to_string(path).map_err(|_| format!("could not read {name}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return Err(format!("empty timing file {name}"));
    }
    let mut records = Vec::with_capacity(lines.len());
    for line in lines {
        if line.trim().is_empty() {
            return Err(format!("blank line in {name}"));
        }
        let item = parse_json(line).map_err(|_| format!("corrupt JSON line in {name}"))?;
        if item.as_object().is_none() {
            return Err(format!("non-object record in {name}"));
        }
        records.push(item);
    }
    Ok(records)
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

fn validate_single_proven_record(
    rec: &JsonValue,
    thresholds_text: &str,
    unshared: &BTreeSet<String>,
    in_ci: bool,
    counts: &mut BTreeMap<String, usize>,
) -> Result<(), String> {
    if let Some(over_val) = rec.get("over")
        && over_val != &JsonValue::Bool(false)
    {
        return Err(String::from("timing record has over != false"));
    }
    if let Some(st) = rec.get("status")
        && !matches!(st.as_str(), Some("green" | "unbounded"))
    {
        return Err(format!("timing record has status {}", st.to_json()));
    }
    if let Some(ex) = rec.get("exit")
        && ex.as_i64() != Some(0)
    {
        return Err(format!("timing record has exit {}", ex.to_json()));
    }
    if rec.get("kind").is_some() {
        return Ok(());
    }
    let Some(key) = rec
        .get("key")
        .and_then(JsonValue::as_str)
        .filter(|k| !k.is_empty())
    else {
        return Err(String::from("budget record missing key"));
    };
    let Some(secs) = rec
        .get("seconds")
        .and_then(JsonValue::as_f64)
        .filter(|s| s.is_finite() && *s >= 0.0)
    else {
        return Err(format!("budget record {key} has invalid seconds"));
    };
    if rec.get("exit").is_none() {
        return Err(format!("budget record {key} missing exit"));
    }
    let tier = if key == "tier0" || unshared.contains(key) {
        None
    } else {
        Some("tier1")
    };
    let (ceiling, _) = held_ceiling(thresholds_text, key, tier, in_ci);
    if let Some(c) = ceiling
        && secs > c
    {
        return Err(format!(
            "{key} took {}s over ceiling {}s",
            format_compact_f64(secs),
            format_compact_f64(c)
        ));
    }
    *counts.entry(key.to_owned()).or_insert(0) += 1;
    Ok(())
}

fn validate_timings_for_proven(
    timings_dir: &Path,
    thresholds_text: &str,
    tier0_gates: &BTreeSet<String>,
    run_id: &str,
) -> Result<BTreeMap<String, usize>, String> {
    if !timings_dir.is_dir() {
        return Err(String::from("timings directory missing"));
    }
    let mut files = Vec::new();
    collect_jsonl_files(timings_dir, &mut files);
    files.sort();
    if files.is_empty() {
        return Err(String::from("no timing jsonl files found"));
    }
    let in_ci = is_ci();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("timing.jsonl");
        let records = parse_jsonl_strict(&path)?;
        let has_run = records.iter().any(|r| r.get("run").is_some());
        let selected: Vec<&JsonValue> = if has_run {
            let matched: Vec<&JsonValue> = records
                .iter()
                .filter(|r| r.get("run").and_then(JsonValue::as_str) == Some(run_id))
                .collect();
            if matched.is_empty() {
                return Err(format!("no timing record for run {run_id} in {name}"));
            }
            matched
        } else {
            records.iter().collect()
        };
        let mut unshared: BTreeSet<String> = tier0_gates.clone();
        let has_tier0 = selected.iter().any(|r| {
            r.get("kind").is_none() && r.get("key").and_then(JsonValue::as_str) == Some("tier0")
        });
        for rec in &selected {
            if rec.get("kind").and_then(JsonValue::as_str) == Some(GROUP_KIND)
                && let Some(job) = rec.get("job").and_then(JsonValue::as_str)
            {
                unshared.insert(job.to_owned());
            }
            if has_tier0
                && rec.get("kind").and_then(JsonValue::as_str) == Some("tier")
                && let Some(gates) = rec.get("gates").and_then(JsonValue::as_array)
            {
                unshared.extend(
                    gates
                        .iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_owned),
                );
            }
        }
        for rec in &selected {
            validate_single_proven_record(rec, thresholds_text, &unshared, in_ci, &mut counts)?;
        }
    }
    Ok(counts)
}

fn verify_run_and_proven_files(
    opts: &AlreadyProvenJudgeOptions,
    head: &MergeHead,
    now_micros: i64,
) -> Result<u64, String> {
    let run_raw = fs::read_to_string(&opts.run_path)
        .map_err(|_| String::from("run file could not be read"))?;
    let run_obj = parse_json(&run_raw).map_err(|_| String::from("malformed JSON"))?;
    if run_obj.as_object().is_none() {
        return Err(String::from("run JSON is not an object"));
    }
    let Some(run_id) = run_matches_common(&run_obj, &opts.repository, &head.head) else {
        return Err(String::from(
            "run does not match repository, workflow, event, status, conclusion, or head",
        ));
    };
    let (ts, _) = run_timestamp_micros(&run_obj)
        .ok_or_else(|| String::from("run timestamp is outside allowed age window"))?;
    if !within_age_window(ts, now_micros, opts.max_age) {
        return Err(String::from("run timestamp is outside allowed age window"));
    }
    let proven_raw = fs::read_to_string(&opts.proven_path)
        .map_err(|_| String::from("proven file could not be read"))?;
    let proven_obj = parse_json(&proven_raw).map_err(|_| String::from("malformed JSON"))?;
    if proven_obj.as_object().is_none() {
        return Err(String::from("proven JSON is not an object"));
    }
    if proven_obj.get("schema").and_then(JsonValue::as_u64) != Some(PROVEN_SCHEMA)
        || proven_obj.get("base").and_then(JsonValue::as_str) != Some(head.base.as_str())
        || proven_obj.get("head").and_then(JsonValue::as_str) != Some(head.head.as_str())
        || proven_obj.get("tree").and_then(JsonValue::as_str) != Some(head.tree.as_str())
    {
        return Err(String::from(
            "proven.json does not match HEAD base, head, and tree",
        ));
    }
    if proven_obj.get("lane").and_then(JsonValue::as_str) == Some("pages") {
        return Err(String::from("PR ran in pages lane"));
    }
    Ok(run_id)
}

#[must_use]
pub fn judge_already_proven(opts: &AlreadyProvenJudgeOptions) -> String {
    let res: Result<(u64, MergeHead), String> = (|| {
        let (head, now_micros) = preflight_proven(
            &opts.root,
            &opts.attempt,
            opts.now.as_deref(),
            opts.max_age,
            opts.head.as_deref(),
        )?;
        let run_id = verify_run_and_proven_files(opts, &head, now_micros)?;
        let thresholds_path = opts.root.join(THRESHOLDS_PATH);
        let thresholds_text = if thresholds_path.is_file() {
            let text = fs::read_to_string(&thresholds_path)
                .map_err(|_| String::from("thresholds.toml could not be read"))?;
            parse_toml(&text).map_err(|_| String::from("thresholds.toml is invalid"))?;
            text
        } else {
            String::new()
        };
        let mut expected: BTreeMap<String, usize> = BTreeMap::new();
        let mut tier0_gates: BTreeSet<String> = BTreeSet::new();
        let justfile_path = opts.root.join("justfile");
        if justfile_path.is_file() {
            let jf = fs::read_to_string(&justfile_path).unwrap_or_default();
            for g in justfile_ordered(&jf, "tier0_gates").unwrap_or_default() {
                tier0_gates.insert(g);
            }
            if let Ok(shape) = shape_ci_jobs(&opts.root, false) {
                for job in &shape.short {
                    expected.insert(job.clone(), 1);
                    tier0_gates.insert(job.clone());
                }
                for entry in &shape.matrix {
                    expected.insert(entry.gate.clone(), entry.shards);
                }
            }
        }
        let counts = validate_timings_for_proven(
            &opts.timings_dir,
            &thresholds_text,
            &tier0_gates,
            &run_id.to_string(),
        )?;
        if counts.get("tier0").copied().unwrap_or(0) < 1 {
            return Err(String::from("missing passing tier0 timing record"));
        }
        for (job, need) in expected {
            if counts.get(&job).copied().unwrap_or(0) < need {
                return Err(format!("missing passing timing record for {job}"));
            }
        }
        Ok((run_id, head))
    })();
    match res {
        Ok((run_id, head)) => {
            append_kv_output(opts.output.as_deref(), "skip", "true");
            let tree12: String = head.tree.chars().take(12).collect();
            let base12: String = head.base.chars().take(12).collect();
            format!(
                "already_proven: skip: PR run {run_id} already settled tree {tree12} against base {base12}"
            )
        }
        Err(reason) => {
            append_kv_output(opts.output.as_deref(), "skip", "false");
            format!("already_proven: run: {reason}")
        }
    }
}

// ============================================================================
// 5. CACHE RESTORE (`ratchet ci cache-restore`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CacheRestoreOptions {
    pub root: PathBuf,
    pub report: Option<PathBuf>,
    pub hit: Option<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheRestoreOutcome {
    pub bytes: u64,
    pub line: String,
}

fn path_bytes(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total: u64 = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            match p.symlink_metadata() {
                Ok(m) if m.is_file() => total = total.saturating_add(m.len()),
                Ok(m) if m.is_dir() => stack.push(p),
                _ => {}
            }
        }
    }
    total
}

#[must_use]
pub fn measure_cache_paths(root: &Path, patterns: &[String]) -> u64 {
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut total: u64 = 0;
    for raw in patterns {
        for matched in expand_glob_paths(root, raw) {
            if seen.insert(matched.clone()) {
                total = total.saturating_add(path_bytes(&matched));
            }
        }
    }
    total
}

fn ci_cache_paths_from_binding(binding: &str) -> Vec<String> {
    let speed = markdown_section(binding, SPEED_SECTION);
    let bullets = markdown_bullets(&speed);
    let Some(line) = bullets.get("Cache") else {
        return Vec::new();
    };
    let lower = line.to_ascii_lowercase();
    if line.starts_with('<') || lower.starts_with("none:") {
        return Vec::new();
    }
    markdown_ticked(line)
        .into_iter()
        .filter(|span| !span.contains(' '))
        .collect()
}

#[must_use]
pub fn run_cache_restore(opts: &CacheRestoreOptions) -> CacheRestoreOutcome {
    let patterns = if opts.paths.is_empty() {
        let binding = fs::read_to_string(opts.root.join(BINDING_PATH)).unwrap_or_default();
        ci_cache_paths_from_binding(&binding)
    } else {
        opts.paths.clone()
    };
    if patterns.is_empty() {
        return CacheRestoreOutcome {
            bytes: 0,
            line: String::from("ratchet-cache: no cache paths configured"),
        };
    }
    let total = measure_cache_paths(&opts.root, &patterns);
    let joined = patterns.join(", ");
    let detail = if total == 0 {
        let why = if opts.hit.as_deref() == Some("") {
            "cold miss"
        } else {
            "nothing restored"
        };
        format!("{joined}: {why}")
    } else {
        joined
    };
    let line = format!("ratchet-cache: restored {total} bytes ({detail})");
    if let Some(ref rep) = opts.report {
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from("cache-restore")),
            ),
            (String::from("bytes"), JsonValue::U64(total)),
            (
                String::from("paths"),
                JsonValue::Array(patterns.into_iter().map(JsonValue::Str).collect()),
            ),
        ];
        fields.extend(run_stamp(&opts.root, None));
        match opts.hit.as_deref() {
            Some("true") => fields.push((String::from("hit"), JsonValue::Bool(true))),
            Some("false") => fields.push((String::from("hit"), JsonValue::Bool(false))),
            Some("") => fields.push((String::from("miss"), JsonValue::Bool(true))),
            _ => {}
        }
        let _ = append_jsonl(&opts.root.join(rep), &JsonValue::Object(fields));
    }
    CacheRestoreOutcome { bytes: total, line }
}

// ============================================================================
// 6. SHARED REPORT (`ratchet ci report`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedReportSpec {
    pub name: String,
    pub producer: String,
    pub paths: Vec<String>,
    pub inputs: Vec<String>,
    pub readers: Vec<String>,
    pub judge: String,
}

fn recipe_of_command(cmd: &str) -> Option<String> {
    let rest = cmd.strip_prefix("just ")?;
    let first = rest.split_whitespace().next()?;
    is_valid_ident(first).then(|| first.to_owned())
}

fn resolve_report_row_inputs(
    row: &[String],
    name: &str,
    scope_bullets: &BTreeMap<String, String>,
) -> Vec<String> {
    let from_col = row
        .get(5)
        .map(|cell| markdown_ticked(cell))
        .unwrap_or_default();
    if !from_col.is_empty() {
        return from_col;
    }
    scope_bullets
        .get(&format!("Scope ({name})"))
        .or_else(|| scope_bullets.get(&format!("Inputs ({name})")))
        .map(|v| markdown_ticked(v))
        .unwrap_or_default()
}

/// # Errors
/// Returns a list of binding problems if the shared reports table is missing or invalid.
pub fn parse_shared_reports(binding: Option<&str>) -> Result<Vec<SharedReportSpec>, Vec<String>> {
    let Some(doc) = binding else {
        return Err(vec![format!("has no '{SHARED_REPORTS_SECTION}' section")]);
    };
    if !markdown_has_section(doc, SHARED_REPORTS_SECTION) {
        return Err(vec![format!("has no '{SHARED_REPORTS_SECTION}' section")]);
    }
    let section = markdown_section(doc, SHARED_REPORTS_SECTION);
    let scope_bullets = markdown_bullets(&section);
    let expected_header: Vec<String> = REPORT_COLUMNS.iter().map(|s| (*s).to_owned()).collect();
    let mut expected_with_inputs = expected_header.clone();
    expected_with_inputs.push(String::from("Inputs"));
    let Some(table) = markdown_tables(&section)
        .into_iter()
        .find(|t| t.header == expected_header || t.header == expected_with_inputs)
    else {
        return Err(vec![format!(
            "'{SHARED_REPORTS_SECTION}' lacks its table with the columns {}",
            REPORT_COLUMNS.join(" | ")
        )]);
    };
    let mut problems = Vec::new();
    let mut reports = Vec::new();
    for row in &table.rows {
        let name = row[0].trim().trim_matches('`');
        if row.iter().any(|c| c.trim().starts_with('<')) {
            problems.push(String::from(
                "the shared reports table still has the template's placeholder row",
            ));
            continue;
        }
        if name.to_ascii_lowercase().starts_with("none:") {
            if name.get(5..).unwrap_or("").trim().len() < REPORT_MIN_REASON {
                problems.push(String::from(
                    "a shared reports row says none with no reason: say why",
                ));
            }
            continue;
        }
        let commands = markdown_ticked(&row[1]);
        let files = markdown_ticked(&row[2]);
        let listed = markdown_ticked(&row[3]);
        let valid_name = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_name
            || commands.len() != 1
            || recipe_of_command(&commands[0]).is_none()
            || files.is_empty()
            || listed.is_empty()
            || !listed.iter().all(|r| recipe_of_command(r).is_some())
        {
            problems.push(format!(
                "the shared reports row '{name}' needs a name, one `just <recipe>` producer, backticked paths and backticked `just <recipe>` readers"
            ));
            continue;
        }
        let judges = markdown_ticked(&row[4]);
        if judges.len() != 1 || !listed.contains(&judges[0]) {
            problems.push(format!(
                "the shared reports row '{name}' needs exactly one judge in `Judged by`, and it is one of the row's readers"
            ));
            continue;
        }
        if listed.len() < REPORT_MIN_READERS {
            problems.push(format!(
                "the shared reports row '{name}' has fewer than two readers, so it is not shared: say `none: <reason>` in its Report cell"
            ));
            continue;
        }
        reports.push(SharedReportSpec {
            name: name.to_owned(),
            producer: commands[0].clone(),
            paths: files,
            inputs: resolve_report_row_inputs(row, name, &scope_bullets),
            readers: listed,
            judge: judges[0].clone(),
        });
    }
    let unique: BTreeSet<&str> = reports.iter().map(|r| r.name.as_str()).collect();
    if unique.len() != reports.len() {
        problems.push(String::from("two shared reports rows have one name"));
    }
    if problems.is_empty() {
        Ok(reports)
    } else {
        Err(problems)
    }
}

#[derive(Debug, Clone)]
pub struct ReportOptions {
    pub root: PathBuf,
    pub name: String,
    pub reader: Option<String>,
    pub produce: Option<String>,
    pub path: Option<String>,
    pub reuse_tree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

const DEFAULT_LOCK_EMPTY_GRACE: Duration = Duration::from_secs(2);
static LOCK_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExistingLockState {
    Live,
    StaleEmpty,
    StaleDeadPid,
}

#[cfg(target_os = "linux")]
fn pid_is_alive(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_or(true, |s| s.success())
}

fn classify_existing_lock(
    lock_path: &Path,
    now: SystemTime,
    empty_grace: Duration,
) -> ExistingLockState {
    let Ok(meta) = fs::metadata(lock_path) else {
        return ExistingLockState::Live;
    };
    let Ok(raw) = fs::read_to_string(lock_path) else {
        return ExistingLockState::Live;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        let expired = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= empty_grace);
        return if expired {
            ExistingLockState::StaleEmpty
        } else {
            ExistingLockState::Live
        };
    }
    if let Ok(pid) = trimmed.parse::<u32>()
        && !pid_is_alive(pid)
    {
        return ExistingLockState::StaleDeadPid;
    }
    ExistingLockState::Live
}

fn sibling_lock_path(lock_path: &Path, suffix: &str) -> PathBuf {
    let mut raw = lock_path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn write_lock_tmp(tmp_path: &Path) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp_path)?;
    writeln!(f, "{}", std::process::id())
}

fn try_acquire_atomic(lock_path: &Path) -> std::io::Result<()> {
    let seq = LOCK_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sibling_lock_path(lock_path, &format!(".tmp.{}.{seq}", std::process::id()));
    let res = write_lock_tmp(&tmp_path).and_then(|()| fs::hard_link(&tmp_path, lock_path));
    let _ = fs::remove_file(&tmp_path);
    res
}

fn acquire_reclaim_lock(reclaim_path: &Path, empty_grace: Duration) -> Option<FileLockGuard> {
    if OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(reclaim_path)
        .is_ok()
    {
        return Some(FileLockGuard {
            lock_path: reclaim_path.to_path_buf(),
        });
    }
    let expired = fs::metadata(reclaim_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= empty_grace);
    if !expired {
        return None;
    }
    let _ = fs::remove_file(reclaim_path);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(reclaim_path)
        .ok()
        .map(|_| FileLockGuard {
            lock_path: reclaim_path.to_path_buf(),
        })
}

fn try_reclaim_stale_lock(lock_path: &Path, empty_grace: Duration) -> bool {
    let reclaim_path = sibling_lock_path(lock_path, ".reclaim");
    let Some(_reclaim_guard) = acquire_reclaim_lock(&reclaim_path, empty_grace) else {
        return false;
    };
    let still_stale = classify_existing_lock(lock_path, SystemTime::now(), empty_grace)
        != ExistingLockState::Live;
    still_stale && fs::remove_file(lock_path).is_ok()
}

struct FileLockGuard {
    lock_path: PathBuf,
}

impl FileLockGuard {
    fn acquire(lock_path: PathBuf, timeout: Duration) -> Result<(Self, f64), String> {
        Self::acquire_with_stale_grace(lock_path, timeout, DEFAULT_LOCK_EMPTY_GRACE)
    }

    fn acquire_with_stale_grace(
        lock_path: PathBuf,
        timeout: Duration,
        empty_grace: Duration,
    ) -> Result<(Self, f64), String> {
        let started = Instant::now();
        loop {
            match try_acquire_atomic(&lock_path) {
                Ok(()) => {
                    return Ok((Self { lock_path }, started.elapsed().as_secs_f64()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let state = classify_existing_lock(&lock_path, SystemTime::now(), empty_grace);
                    if state != ExistingLockState::Live
                        && try_reclaim_stale_lock(&lock_path, empty_grace)
                    {
                        continue;
                    }
                    if started.elapsed() >= timeout {
                        return Err(format!(
                            "timed out waiting for lock {}",
                            lock_path.display()
                        ));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    return Err(format!("cannot create lock {}: {e}", lock_path.display()));
                }
            }
        }
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn read_held_report(record_path: &Path) -> Option<(String, String, i32)> {
    let raw = fs::read_to_string(record_path).ok()?;
    let val = parse_json(&raw).ok()?;
    let run = val.get("run")?.as_str()?.to_owned();
    let content = val.get("content")?.as_str()?.to_owned();
    let status = i32::try_from(val.get("status")?.as_i64()?).ok()?;
    Some((run, content, status))
}

fn resolve_report_spec(opts: &ReportOptions) -> Result<(SharedReportSpec, String), ReportOutcome> {
    if let Some(ref prod_cmd) = opts.produce {
        let paths = opts.path.clone().into_iter().collect::<Vec<_>>();
        let reader_name = opts
            .reader
            .clone()
            .unwrap_or_else(|| String::from("direct"));
        return Ok((
            SharedReportSpec {
                name: opts.name.clone(),
                producer: prod_cmd.clone(),
                paths,
                inputs: Vec::new(),
                readers: vec![format!("just {reader_name}")],
                judge: format!("just {reader_name}"),
            },
            reader_name,
        ));
    }
    let binding = fs::read_to_string(opts.root.join(BINDING_PATH)).ok();
    let reports = parse_shared_reports(binding.as_deref()).map_err(|problems| ReportOutcome {
        exit_code: 1,
        stdout: String::new(),
        stderr: format!("report: {BINDING_PATH}: {}\n", problems.join("; ")),
    })?;
    let Some(found) = reports.into_iter().find(|r| r.name == opts.name) else {
        return Err(ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!(
                "report: '{SHARED_REPORTS_SECTION}' names no report '{}'\n",
                opts.name
            ),
        });
    };
    let reader = opts
        .reader
        .clone()
        .unwrap_or_else(|| recipe_of_command(&found.judge).unwrap_or_default());
    let reader_recipes: Vec<String> = found
        .readers
        .iter()
        .filter_map(|r| recipe_of_command(r))
        .collect();
    if opts.reader.is_some() && !reader_recipes.contains(&reader) {
        return Err(ReportOutcome {
            exit_code: 2,
            stdout: String::new(),
            stderr: format!(
                "report {}: '{reader}' is not one of its readers in '{SHARED_REPORTS_SECTION}'\n",
                found.name
            ),
        });
    }
    if let Some(ref p) = opts.path
        && !found.paths.contains(p)
    {
        return Err(ReportOutcome {
            exit_code: 2,
            stdout: String::new(),
            stderr: format!(
                "report {}: '{p}' is not a path the {} row of {SHARED_REPORTS_SECTION} in {BINDING_PATH} lists\n",
                found.name, found.name
            ),
        });
    }
    Ok((found, reader))
}

fn obtain_shared_report(
    opts: &ReportOptions,
    spec: &SharedReportSpec,
    scope_paths: &[String],
    (record_path, log_path): (&Path, &Path),
    run_id: &str,
    reuse_disabled: bool,
    stderr: &mut String,
) -> i32 {
    let effective_scope: &[String] = if scope_paths.is_empty() {
        &spec.inputs
    } else {
        scope_paths
    };
    let content = tree_id_scoped(&opts.root, effective_scope, &spec.paths, false);
    let stored = read_held_report(record_path);
    if !run_id.is_empty()
        && let Some((ref s_run, ref s_content, s_status)) = stored
        && s_run == run_id
        && s_content == &content
    {
        return s_status;
    }
    if opts.reuse_tree
        && !reuse_disabled
        && let Some((_, ref s_content, 0)) = stored
        && s_content == &content
        && spec.paths.iter().all(|p| opts.root.join(p).exists())
    {
        return 0;
    }
    if !run_id.is_empty()
        && let Some((ref s_run, _, _)) = stored
        && s_run == run_id
    {
        let _ = writeln!(
            stderr,
            "report {}: produced again, because the tree's content changed since this run produced it",
            spec.name
        );
    }
    let _ = fs::remove_file(record_path);
    let words = shell_split(&spec.producer);
    let run_status = if let Some((prog, args)) = words.split_first() {
        match Command::new(prog)
            .args(args)
            .current_dir(&opts.root)
            .output()
        {
            Ok(out) => {
                let mut combined = out.stdout;
                combined.extend_from_slice(&out.stderr);
                let _ = fs::write(log_path, &combined);
                out.status.code().unwrap_or(1)
            }
            Err(e) => {
                let _ = fs::write(log_path, format!("failed to execute {prog}: {e}\n"));
                127
            }
        }
    } else {
        let _ = fs::write(log_path, "empty producer command\n");
        1
    };
    let payload = JsonValue::Object(vec![
        (String::from("run"), JsonValue::Str(run_id.to_owned())),
        (String::from("content"), JsonValue::Str(content.clone())),
        (
            String::from("status"),
            JsonValue::I64(i64::from(run_status)),
        ),
    ]);
    let _ = atomic_write(record_path, &payload.to_json());
    if !run_id.is_empty() {
        let producer_name =
            recipe_of_command(&spec.producer).unwrap_or_else(|| spec.producer.clone());
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from("report-producer")),
            ),
            (String::from("report"), JsonValue::Str(spec.name.clone())),
            (String::from("producer"), JsonValue::Str(producer_name)),
        ];
        fields.extend(run_stamp(&opts.root, Some(&content)));
        let _ = append_jsonl(&opts.root.join(TIMING_PATH), &JsonValue::Object(fields));
    }
    run_status
}

const DEFAULT_REPORT_LOCK_TIMEOUT_SECS: u64 = 900;

#[must_use]
pub fn run_shared_report(opts: &ReportOptions) -> ReportOutcome {
    run_shared_report_scoped(opts, &[])
}

#[must_use]
pub fn run_shared_report_scoped(opts: &ReportOptions, scope_paths: &[String]) -> ReportOutcome {
    let run_id = env::var(RUN_ENV).unwrap_or_default();
    let reuse_disabled = is_ci() || env_non_empty(BITING_ENV).is_some();
    let lock_wait = env::var(LOCK_WAIT_ENV).ok();
    run_shared_report_with_scope(
        opts,
        scope_paths,
        Duration::from_secs(DEFAULT_REPORT_LOCK_TIMEOUT_SECS),
        &run_id,
        reuse_disabled,
        lock_wait.as_deref(),
    )
}

#[cfg(test)]
fn run_shared_report_with(
    opts: &ReportOptions,
    lock_timeout: Duration,
    run_id: &str,
    reuse_disabled: bool,
    lock_wait_log: Option<&str>,
) -> ReportOutcome {
    run_shared_report_with_scope(
        opts,
        &[],
        lock_timeout,
        run_id,
        reuse_disabled,
        lock_wait_log,
    )
}

fn run_shared_report_with_scope(
    opts: &ReportOptions,
    scope_paths: &[String],
    lock_timeout: Duration,
    run_id: &str,
    reuse_disabled: bool,
    lock_wait_log: Option<&str>,
) -> ReportOutcome {
    let (spec, effective_reader) = match resolve_report_spec(opts) {
        Ok(pair) => pair,
        Err(early) => return early,
    };
    let wanted: Vec<String> = match &opts.path {
        Some(p) => vec![p.clone()],
        None => spec.paths.clone(),
    };
    let shard = env_non_empty_or("SHARD", "1");
    let shards = env_non_empty_or("SHARDS", "1");
    let folder = opts.root.join(STATE_DIR).join("reports");
    if let Err(err) = fs::create_dir_all(&folder) {
        return ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("report {}: cannot create state dir: {err}\n", spec.name),
        };
    }
    let key = format!("{}-{shard}of{shards}", spec.name);
    let lock_path = folder.join(format!("{key}.lock"));
    let record_path = folder.join(format!("{key}.json"));
    let log_path = folder.join(format!("{key}.log"));
    let (_guard, wait_secs) = match FileLockGuard::acquire(lock_path, lock_timeout) {
        Ok(g) => g,
        Err(err) => {
            return ReportOutcome {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("report {}: {err}\n", spec.name),
            };
        }
    };
    if let Some(target) = lock_wait_log {
        let trimmed = target.trim();
        if !trimmed.is_empty()
            && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(trimmed)
        {
            let _ = writeln!(f, "{:.6}", wait_secs.max(0.0));
        }
    }
    let mut stderr = String::new();
    let status = obtain_shared_report(
        opts,
        &spec,
        scope_paths,
        (&record_path, &log_path),
        run_id,
        reuse_disabled,
        &mut stderr,
    );
    if status != 0 {
        let judge = recipe_of_command(&spec.judge).unwrap_or_default();
        if effective_reader == judge
            && let Ok(log_text) = fs::read_to_string(&log_path)
        {
            stderr.push_str(&log_text);
        }
        let _ = writeln!(
            stderr,
            "report {}: `{}` exited {status}; `{judge}` judges the failure",
            spec.name, spec.producer
        );
        return ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr,
        };
    }
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|p| !opts.root.join(p).exists())
        .collect();
    if !missing.is_empty() {
        let joined: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
        let _ = writeln!(
            stderr,
            "report {}: `{}` wrote no {}",
            spec.name,
            spec.producer,
            joined.join(", ")
        );
        return ReportOutcome {
            exit_code: 1,
            stdout: String::new(),
            stderr,
        };
    }
    let stdout = if wanted.is_empty() {
        String::new()
    } else {
        format!("{}\n", wanted.join("\n"))
    };
    ReportOutcome {
        exit_code: 0,
        stdout,
        stderr,
    }
}

// ============================================================================
// 7. RED GATES (`ratchet ci red-gates`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedParallelGate {
    pub name: String,
    pub output: Vec<String>,
    pub status: String,
    pub red: bool,
}

fn parse_parallel_status_line(line: &str) -> Option<(String, bool)> {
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

fn tail_lines(output: &[String], max_lines: usize) -> Vec<String> {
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

fn bind_ephemeral_port(addr: &str) -> Result<u16, String> {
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

fn first_resolved_addr(
    addr: Option<SocketAddr>,
    host: &str,
    port: u16,
) -> Result<SocketAddr, String> {
    addr.ok_or_else(|| format!("no address resolved for {host}:{port}"))
}

fn resolve_socket_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let mut addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {host}:{port}: {e}"))?;
    first_resolved_addr(addrs.next(), host, port)
}

fn format_http_host_header(parsed: &ParsedServiceUrl) -> String {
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

fn is_url_listening(url: &str) -> bool {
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

fn parse_listen_target(spec: &str, default_port: u16) -> Result<SocketAddr, String> {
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

fn unmap_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

fn decode_hex_bytes(hex: &str) -> Option<Vec<u8>> {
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

fn decode_proc_hex_addr(field: &str) -> Option<(IpAddr, u16)> {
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

fn parse_proc_tcp_listeners(content: &str) -> BTreeMap<String, (IpAddr, u16)> {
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

fn read_proc_tcp_table_at(proc_root: &Path, pid: u32) -> BTreeMap<String, (IpAddr, u16)> {
    let mut table = BTreeMap::new();
    for kind in ["tcp", "tcp6"] {
        let path = proc_root.join(pid.to_string()).join("net").join(kind);
        if let Ok(text) = fs::read_to_string(path) {
            table.extend(parse_proc_tcp_listeners(&text));
        }
    }
    table
}

fn parse_proc_stat_entry(stat: &str) -> Option<(u32, u32)> {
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

fn collect_service_sockets_at(proc_root: &Path, group_pid: u32) -> BTreeSet<String> {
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

fn judge_loopback_listeners(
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

fn check_loopback_only(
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

fn check_listens_specs(ready_url: &str, listens: &[String]) -> Vec<String> {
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

struct ProcessGroupGuard {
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

    fn stop_group_with_grace(&mut self, grace: Duration) {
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

fn spawn_boot_service(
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

fn format_boot_tail(log_path: &Path, exited: bool) -> Vec<String> {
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

fn contains_word_token(haystack: &str, needle: &str) -> bool {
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

struct ReadyPollResult {
    not_ready: Option<String>,
    exited: bool,
    early_code: Option<i32>,
}

fn wait_for_service_ready(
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

fn evaluate_refusal(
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

struct ExpandedServicePlan {
    boot: String,
    ready: String,
    listens: Vec<String>,
    command: Vec<String>,
    envs: BTreeMap<String, String>,
    refuse: Option<(String, bool)>,
}

fn prepare_service_plan(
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

fn attempt_with_service(
    opts: &WithServiceOptions,
    picked: bool,
    refuse_spec: Option<&str>,
) -> (i32, Vec<String>, bool) {
    attempt_with_service_on(opts, picked, refuse_spec, "127.0.0.1:0")
}

fn prepare_unoccupied_plan(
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

struct HeldRequest {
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

fn write_atomic_marker(path: &Path, content: &str) {
    let mut pending = path.as_os_str().to_os_string();
    pending.push(".pending");
    let pending_path = PathBuf::from(pending);
    let _ = fs::write(&pending_path, content).and_then(|()| fs::rename(&pending_path, path));
}

fn open_held_request(sending_path: &Path, timeout: Duration) -> Option<HeldRequest> {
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

fn wait_for_sending_or_exit(child: &mut Child, sending: &Path, timeout_secs: f64) -> Option<i32> {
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

fn wait_until_signal_or_exit(child: &mut Child, signal_after_secs: f64) -> Option<i32> {
    let signal_at = Instant::now() + Duration::from_secs_f64(signal_after_secs.max(0.01));
    while Instant::now() < signal_at {
        if let Ok(Some(st)) = child.try_wait() {
            return Some(st.code().unwrap_or(1));
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

fn run_graceful_command(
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

fn attempt_with_service_on(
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

#[cfg(test)]
#[allow(clippy::too_many_lines, clippy::unnecessary_wraps)]
mod tests {
    use super::*;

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
