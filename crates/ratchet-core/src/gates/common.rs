use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{JsonValue, escape_json_string};
use crate::toml::parse_toml;

pub const BINDING_PATH: &str = "docs/process/binding.md";
pub const MANIFEST_PATH: &str = "guards/manifest.toml";
pub const THRESHOLDS_PATH: &str = "quality/thresholds.toml";

const FALLBACK_BRANCHES: [&str; 2] = ["main", "master"];
const BINARY_SNIFF_BYTES: usize = 8000;

pub struct GateOutcome {
    pub gate: String,
    pub passed: bool,
    pub lines: Vec<String>,
    pub summary: Option<String>,
}

impl GateOutcome {
    #[must_use]
    pub fn report(gate: &str, problems: Vec<String>, base: Option<&str>) -> Self {
        let passed = problems.is_empty();
        let outcome = if passed { "green" } else { "red" };
        let where_clause = base.map_or_else(String::new, |rev| {
            let short: String = rev.chars().take(12).collect();
            format!(" against {short}")
        });
        Self {
            gate: String::from(gate),
            passed,
            lines: problems,
            summary: Some(format!("{gate}: {outcome}{where_clause}")),
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        if let Some(summary) = &self.summary {
            out.push_str(summary);
            out.push('\n');
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let mut entries = vec![
            (String::from("gate"), JsonValue::Str(self.gate.clone())),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("lines"),
                JsonValue::Array(
                    self.lines
                        .iter()
                        .map(|s| JsonValue::Str(s.clone()))
                        .collect(),
                ),
            ),
        ];
        if let Some(summary) = &self.summary {
            entries.push((String::from("summary"), JsonValue::Str(summary.clone())));
        }
        JsonValue::Object(entries).to_json()
    }
}

#[must_use]
pub fn git_raw(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

#[must_use]
pub fn git_trimmed(root: &Path, args: &[&str]) -> Option<String> {
    git_raw(root, args).map(|s| s.trim().to_owned())
}

#[must_use]
pub fn git_show(root: &Path, rev: &str, path: &str) -> Option<String> {
    let spec = format!("{rev}:{path}");
    git_raw(root, &["show", &spec])
}

#[must_use]
pub fn read_text_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let end = bytes.len().min(BINARY_SNIFF_BYTES);
    if bytes[..end].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[must_use]
pub fn split_nul(raw: &str) -> Vec<String> {
    raw.split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn binding_default_branch(binding: &str) -> Option<String> {
    for line in binding.lines() {
        if let Some(rest) = line.strip_prefix("- Default branch: `")
            && let Some(branch) = rest.strip_suffix('`')
            && !branch.is_empty()
        {
            return Some(branch.to_owned());
        }
    }
    None
}

fn config_default_branch(root: &Path) -> Option<String> {
    let text = read_text_file(&root.join(crate::CONFIG_FILENAME))?;
    let parsed = parse_toml(&text).ok()?;
    parsed
        .get("project")
        .and_then(|v| v.get("default_branch"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[must_use]
pub fn default_branches(root: &Path) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut push_unique = |item: String| {
        if !candidates.iter().any(|existing| existing == &item) {
            candidates.push(item);
        }
    };
    if let Some(remote_head) = git_trimmed(
        root,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) && !remote_head.is_empty()
    {
        push_unique(remote_head);
    }
    if let Some(binding) = read_text_file(&root.join(BINDING_PATH))
        && let Some(branch) = binding_default_branch(&binding)
    {
        push_unique(format!("origin/{branch}"));
        push_unique(branch);
    }
    if let Some(branch) = config_default_branch(root) {
        push_unique(format!("origin/{branch}"));
        push_unique(branch);
    }
    for name in FALLBACK_BRANCHES {
        push_unique(format!("origin/{name}"));
        push_unique(String::from(name));
    }
    candidates
}

fn git_nonempty(root: &Path, args: &[&str]) -> Option<String> {
    git_trimmed(root, args).filter(|s| !s.is_empty())
}

#[must_use]
pub fn base_commit(root: &Path, explicit_base: Option<&str>) -> Option<String> {
    let head = git_trimmed(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let branches = explicit_base.map_or_else(
        || default_branches(root),
        |explicit| vec![String::from(explicit)],
    );
    for branch in branches {
        let Some(merge_base) = git_nonempty(root, &["merge-base", "HEAD", &branch]) else {
            continue;
        };
        let stripped = branch.strip_prefix("origin/").unwrap_or(&branch);
        if head.as_deref() == Some(branch.as_str()) || head.as_deref() == Some(stripped) {
            return git_nonempty(root, &["rev-parse", "HEAD~1"]);
        }
        return Some(merge_base);
    }
    git_nonempty(root, &["rev-parse", "HEAD~1"])
}

#[must_use]
pub fn tracked_paths(root: &Path) -> Vec<String> {
    let raw = git_raw(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )
    .unwrap_or_default();
    let set: BTreeSet<String> = split_nul(&raw)
        .into_iter()
        .filter(|path| root.join(path).is_file())
        .collect();
    set.into_iter().collect()
}

#[must_use]
pub fn changed_paths(root: &Path, base: &str) -> Vec<String> {
    let tracked =
        git_raw(root, &["diff", "--name-only", "--no-renames", "-z", base]).unwrap_or_default();
    let untracked = git_raw(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            ":/",
        ],
    )
    .unwrap_or_default();
    let mut set = BTreeSet::new();
    for path in split_nul(&tracked) {
        set.insert(path);
    }
    for path in split_nul(&untracked) {
        set.insert(path);
    }
    set.into_iter().collect()
}

#[must_use]
pub fn commit_subjects(root: &Path, base: &str, head: &str) -> Vec<String> {
    let range = format!("{base}..{head}");
    let raw = git_raw(root, &["log", "--no-merges", "--format=%s", &range]).unwrap_or_default();
    raw.lines()
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect()
}

fn normalize_posix(raw: &str) -> String {
    raw.split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn match_char_class(class: &[char], ch: char) -> bool {
    let (negated, body) = match class.first() {
        Some('!' | '^') => (true, &class[1..]),
        _ => (false, class),
    };
    let mut matched = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == '-' {
            if ch >= body[i] && ch <= body[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == body[i] {
                matched = true;
            }
            i += 1;
        }
    }
    if negated { !matched } else { matched }
}

fn match_segment_chars(pat: &[char], txt: &[char]) -> bool {
    let mut p = 0;
    let mut t = 0;
    let mut star_p: Option<usize> = None;
    let mut star_t = 0;
    while t < txt.len() {
        if p < pat.len() && pat[p] == '*' {
            while p < pat.len() && pat[p] == '*' {
                p += 1;
            }
            star_p = Some(p);
            star_t = t;
        } else if p < pat.len() && pat[p] == '?' {
            p += 1;
            t += 1;
        } else if p < pat.len()
            && pat[p] == '['
            && let Some(rel_end) = pat[p + 1..].iter().position(|&c| c == ']')
        {
            let end = p + 1 + rel_end;
            if match_char_class(&pat[p + 1..end], txt[t]) {
                p = end + 1;
                t += 1;
            } else if let Some(sp) = star_p {
                star_t += 1;
                t = star_t;
                p = sp;
            } else {
                return false;
            }
        } else if p < pat.len() && pat[p] == txt[t] {
            p += 1;
            t += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            t = star_t;
            p = sp;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat[0] == "**" {
        if pat.len() == 1 {
            return true;
        }
        return (0..=path.len()).any(|idx| match_segments(&pat[1..], &path[idx..]));
    }
    if path.is_empty() {
        return false;
    }
    let pattern_chars: Vec<char> = pat[0].chars().collect();
    let target_chars: Vec<char> = path[0].chars().collect();
    match_segment_chars(&pattern_chars, &target_chars) && match_segments(&pat[1..], &path[1..])
}

#[must_use]
pub fn glob_match(path: &str, pattern: &str) -> bool {
    let norm_path = normalize_posix(path);
    let norm_pat = normalize_posix(pattern);
    if norm_pat.is_empty() {
        return norm_path.is_empty();
    }
    let pattern_parts: Vec<&str> = norm_pat.split('/').collect();
    let target_parts: Vec<&str> = if norm_path.is_empty() {
        Vec::new()
    } else {
        norm_path.split('/').collect()
    };
    match_segments(&pattern_parts, &target_parts)
}

#[must_use]
pub fn matches_any(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pat| glob_match(path, pat))
}

#[must_use]
pub fn strip_heading_comment(line: &str) -> &str {
    let trimmed = line.trim();
    if let Some(pos) = trimmed.find("<!--") {
        trimmed[..pos].trim_end()
    } else {
        trimmed
    }
}

#[must_use]
pub fn markdown_section(doc: &str, heading: &str) -> Option<String> {
    let mut lines = doc.lines();
    let mut found = false;
    for line in lines.by_ref() {
        if strip_heading_comment(line) == heading {
            found = true;
            break;
        }
    }
    if !found {
        return None;
    }
    let mut body = Vec::new();
    for line in lines {
        if line.starts_with("## ") {
            break;
        }
        body.push(line);
    }
    Some(body.join("\n"))
}

pub struct MarkdownTable {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

fn split_md_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') {
        return None;
    }
    let inner = trimmed.strip_prefix('|')?.trim_end();
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            cur.push_str("\\|");
            let _ = chars.next();
        } else if ch == '|' {
            cells.push(cur.trim().to_owned());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur.trim().to_owned());
    Some(cells)
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let trimmed = cell.trim();
            !trimmed.is_empty() && trimmed.chars().all(|c| matches!(c, '-' | ':'))
        })
}

#[must_use]
pub fn markdown_tables(section_body: &str) -> Vec<MarkdownTable> {
    let lines: Vec<&str> = section_body.lines().collect();
    let mut tables = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() {
        if let Some(header) = split_md_row(lines[i])
            && let Some(sep) = split_md_row(lines[i + 1])
            && header.len() == sep.len()
            && is_separator_row(&sep)
        {
            let cols = header.len();
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len() {
                if let Some(row) = split_md_row(lines[i])
                    && row.len() == cols
                {
                    rows.push(row);
                    i += 1;
                } else {
                    break;
                }
            }
            tables.push(MarkdownTable { header, rows });
        } else {
            i += 1;
        }
    }
    tables
}

#[must_use]
pub fn extract_backticks(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let content = &after[..end];
        if !content.is_empty() {
            found.push(content.to_owned());
        }
        rest = &after[end + 1..];
    }
    found
}

#[must_use]
pub fn markdown_bullets(section_body: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in section_body.lines() {
        if let Some(rest) = line.strip_prefix("- ")
            && let Some((label, value)) = rest.split_once(':')
        {
            map.insert(label.trim().to_owned(), value.trim().to_owned());
        }
    }
    map
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SimpleDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl SimpleDate {
    #[must_use]
    pub fn parse_iso(raw: &str) -> Option<Self> {
        let bytes = raw.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        if !bytes[0..4].iter().all(u8::is_ascii_digit)
            || !bytes[5..7].iter().all(u8::is_ascii_digit)
            || !bytes[8..10].iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        let year = raw[0..4].parse::<i32>().ok()?;
        let month = raw[5..7].parse::<u32>().ok()?;
        let day = raw[8..10].parse::<u32>().ok()?;
        if day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    #[must_use]
    pub fn from_epoch_days(days_since_unix_epoch: i64) -> Self {
        let z = days_since_unix_epoch + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = y + i64::from(m <= 2);
        Self {
            year: i32::try_from(year).unwrap_or(1970),
            month: u32::try_from(m).unwrap_or(1),
            day: u32::try_from(d).unwrap_or(1),
        }
    }

    #[must_use]
    pub const fn to_epoch_days(self) -> i64 {
        let y = self.year as i64 - if self.month <= 2 { 1 } else { 0 };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = self.month as i64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + self.day as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    #[must_use]
    pub fn today_utc() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        Self::from_epoch_days(secs.div_euclid(86_400))
    }
}

impl fmt::Display for SimpleDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i32, month: u32) -> u32 {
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
pub fn format_json_pretty(value: &JsonValue, indent: usize) -> String {
    let mut out = String::new();
    write_json_pretty(value, indent, &mut out);
    out
}

fn write_json_pretty(value: &JsonValue, indent: usize, out: &mut String) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::U64(n) => {
            let _ = write!(out, "{n}");
        }
        JsonValue::I64(n) => {
            let _ = write!(out, "{n}");
        }
        JsonValue::Float(raw) => out.push_str(raw),
        JsonValue::Str(s) => out.push_str(&escape_json_string(s)),
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            let child = indent + 2;
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..child {
                    out.push(' ');
                }
                write_json_pretty(item, child, out);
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
            let child = indent + 2;
            for (idx, (k, v)) in entries.iter().enumerate() {
                if idx > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..child {
                    out.push(' ');
                }
                out.push_str(&escape_json_string(k));
                out.push_str(": ");
                write_json_pretty(v, child, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
    }
}

pub(crate) fn rust_char_literal_end(line: &str, quote_idx: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let after = quote_idx + 1;
    if bytes.get(after) == Some(&b'\\') {
        let mut j = after + 2;
        while j < bytes.len() && bytes[j] != b'\'' {
            j += 1;
        }
        return (j < bytes.len()).then_some(j + 1);
    }
    let ch = line[after..].chars().next()?;
    let close = after + ch.len_utf8();
    (bytes.get(close) == Some(&b'\'')).then_some(close + 1)
}
