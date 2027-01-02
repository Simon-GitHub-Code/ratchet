use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::ci_ops::{base_commit, markdown_section, markdown_tables};
use crate::config::glob_matches;
use crate::json::{JsonValue, parse_json};
use crate::pipeline::{git_run, git_trimmed, today_iso};
use crate::triggers::Regex;

const LANE_RULES: &[(&str, &[&str])] = &[
    ("docs/adr/*.md", &[]),
    (
        "docs/adr/0034-*.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "docs/*.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "docs/harness/*.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "docs/research/*.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "docs/model/*.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "docs/acceptance.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "README.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        "CHANGELOG.md",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        ".claude-plugin/plugin.json",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
    (
        ".claude-plugin/marketplace.json",
        &["hooks/tests/test_cli_templates_and_skills.py"],
    ),
];

fn lane_rule_matches(pattern: &str, path: &str) -> bool {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        path.starts_with(prefix)
            && path.ends_with(suffix)
            && path.len() >= prefix.len() + suffix.len()
            && !path[prefix.len()..path.len() - suffix.len()].contains('/')
    } else {
        pattern == path
    }
}

#[must_use]
pub fn lane_owed(paths: &[String]) -> Option<Vec<String>> {
    if paths.is_empty() {
        return None;
    }
    let mut tests = BTreeSet::new();
    for path in paths {
        let mut matched = false;
        for &(pat, rule_tests) in LANE_RULES {
            if lane_rule_matches(pat, path) {
                matched = true;
                for &t in rule_tests {
                    tests.insert(t.to_owned());
                }
            }
        }
        if !matched {
            return None;
        }
    }
    Some(tests.into_iter().collect())
}

fn lane_changed(root: &Path, base: &str) -> Option<Vec<String>> {
    if base.is_empty() {
        return None;
    }
    let merge_base = git_trimmed(root, &["merge-base", base, "HEAD"])?;
    let listing = git_run(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &merge_base,
            "HEAD",
        ],
    )
    .unwrap_or_default();
    Some(
        listing
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

#[must_use]
pub fn lane_for(root: &Path, base: &str) -> String {
    let Some(paths) = lane_changed(root, base) else {
        return String::from("full");
    };
    let Some(tests) = lane_owed(&paths) else {
        return String::from("full");
    };
    if tests.is_empty() {
        String::from("pages")
    } else {
        format!("pages {}", tests.join(" "))
    }
}

#[must_use]
pub fn lane_touches(root: &Path, base: &str, wanted: &[String]) -> bool {
    let Some(found) = lane_changed(root, base) else {
        return true;
    };
    found.iter().any(|p| wanted.contains(p))
}

const QUESTIONS_LOG: &str = ".ratchet/questions.tsv";
const QUESTIONS_HEADER: &str = "date\tskill\tkey\tkind\trecommended";
const QUESTIONS_STREAK: usize = 3;

#[must_use]
pub fn is_question_key(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut prev_sep = true;
    for ch in name.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            prev_sep = false;
        } else if (ch == '.' || ch == '-') && !prev_sep {
            prev_sep = true;
        } else {
            return false;
        }
    }
    !prev_sep
}

#[allow(clippy::needless_pass_by_value)]
fn q_io_err(e: std::io::Error) -> (i32, String) {
    (1, format!("questions: {e}"))
}

#[allow(clippy::missing_errors_doc)]
pub fn record_question(
    root: &Path,
    skill: &str,
    key: &str,
    kind: &str,
    recommended: &str,
) -> Result<String, (i32, String)> {
    let wrong: Vec<&str> = [skill, key]
        .into_iter()
        .filter(|s| !is_question_key(s))
        .collect();
    if !wrong.is_empty() {
        return Err((
            2,
            format!(
                "questions: not a key of lower-case words joined by `.` or `-`: {}",
                wrong.join(", ")
            ),
        ));
    }
    let log = root.join(QUESTIONS_LOG);
    let _ = log.parent().map(fs::create_dir_all);
    if !log.is_file() {
        fs::write(&log, format!("{QUESTIONS_HEADER}\n")).map_err(q_io_err)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(q_io_err)?;
    writeln!(
        file,
        "{}\t{skill}\t{key}\t{kind}\t{recommended}",
        today_iso()
    )
    .map_err(q_io_err)?;
    Ok(format!("questions: recorded {key}"))
}

fn standing_question_keys(root: &Path) -> BTreeSet<String> {
    let Ok(agents) = fs::read_to_string(root.join("AGENTS.md")) else {
        return BTreeSet::new();
    };
    let section = markdown_section(&agents, "## Standing answers");
    section
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("- `")
                .and_then(|rest| rest.split_once('`'))
                .map(|(k, _)| k.to_owned())
        })
        .collect()
}

#[must_use]
pub fn question_proposals(root: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(root.join(QUESTIONS_LOG)) else {
        return Vec::new();
    };
    let mut streaks: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, String> = BTreeMap::new();
    for row in raw.lines().skip(1) {
        let cells: Vec<&str> = row.split('\t').collect();
        if cells.len() != 5 {
            continue;
        }
        let name = cells[2].to_owned();
        let kind = cells[3].to_owned();
        let recommended = cells[4];
        let next = if recommended == "yes" {
            streaks.get(&name).copied().unwrap_or(0) + 1
        } else {
            0
        };
        streaks.insert(name.clone(), next);
        kinds.insert(name, kind);
    }
    let settled = standing_question_keys(root);
    streaks
        .into_iter()
        .filter(|(name, count)| {
            *count >= QUESTIONS_STREAK
                && kinds.get(name).map(String::as_str) != Some("direction")
                && !settled.contains(name)
        })
        .map(|(name, count)| {
            format!(
                "you have taken the recommendation for `{name}` {count} times running: say the word and it becomes a standing answer in AGENTS.md, no longer asked"
            )
        })
        .collect()
}

pub const TIMED_DEFAULT_GRACE: f64 = 5.0;
pub const TIMED_TIMEOUT_EXIT: i32 = 124;
pub const TIMED_NOT_FOUND_EXIT: i32 = 127;

fn kill_child_pgroup(child: &mut Child, grace: Duration) {
    let pid = child.id();
    #[cfg(unix)]
    {
        let target_group = format!("-{pid}");
        let send = |sig: &str| {
            Command::new("kill")
                .args([sig, "--", &target_group])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let _ = send("-TERM");
        let deadline = Instant::now() + grace;
        let mut reaped = false;
        while Instant::now() < deadline {
            if !reaped && matches!(child.try_wait(), Ok(Some(_))) {
                reaped = true;
            }
            if reaped && !send("-0") {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = send("-KILL");
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[must_use]
pub fn run_timed(command: &[String], seconds: f64, grace: f64) -> (i32, Option<String>) {
    let Some((prog, rest)) = command.split_first() else {
        return (
            2,
            Some(String::from("timed: missing command after seconds")),
        );
    };
    let mut cmd = Command::new(prog);
    cmd.args(rest).stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return (
                TIMED_NOT_FOUND_EXIT,
                Some(format!("timed: cannot run {prog}: {err}")),
            );
        }
    };
    let limit = Duration::from_secs_f64(seconds);
    let grace_dur = Duration::from_secs_f64(grace);
    let deadline = Instant::now() + limit;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            #[cfg(unix)]
            let code = {
                use std::os::unix::process::ExitStatusExt;
                status
                    .code()
                    .or_else(|| status.signal().map(|s| 128 + s))
                    .unwrap_or(1)
            };
            #[cfg(not(unix))]
            let code = status.code().unwrap_or(1);
            return (code, None);
        }
        if Instant::now() >= deadline {
            kill_child_pgroup(&mut child, grace_dur);
            return (
                TIMED_TIMEOUT_EXIT,
                Some(format!("timed: {prog} timed out after {seconds}s")),
            );
        }
        thread::sleep(Duration::from_millis(15));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectOutputRule {
    pub paths: Vec<String>,
    pub pattern: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectOutputsReport {
    pub base_missing: bool,
    pub added: Vec<String>,
    pub altered: Vec<String>,
}

impl ExpectOutputsReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("added"),
                JsonValue::Array(self.added.iter().cloned().map(JsonValue::Str).collect()),
            ),
            (
                String::from("altered"),
                JsonValue::Array(self.altered.iter().cloned().map(JsonValue::Str).collect()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        if self.base_missing {
            return String::from(
                "expect-outputs: none: there is no commit to compare the tree with\n",
            );
        }
        if self.added.is_empty() && self.altered.is_empty() {
            return String::from("expect-outputs: none\n");
        }
        let mut out = String::new();
        for p in &self.added {
            out.push_str("added\t");
            out.push_str(p);
            out.push('\n');
        }
        for p in &self.altered {
            out.push_str("altered\t");
            out.push_str(p);
            out.push('\n');
        }
        out
    }
}

fn unwrap_cell(cell: &str) -> String {
    cell.trim()
        .strip_prefix('`')
        .unwrap_or(cell.trim())
        .strip_suffix('`')
        .unwrap_or(cell.trim())
        .trim()
        .to_owned()
}

#[must_use]
pub fn parse_expect_output_rules(binding: &str) -> Vec<ExpectOutputRule> {
    let sec = markdown_section(binding, "## Recorded outputs");
    let tables = markdown_tables(&sec);
    let Some(table) = tables.first() else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for row in &table.rows {
        let first = row.first().map_or("", String::as_str);
        let second = row.get(1).map_or("", String::as_str);
        let paths_cell = unwrap_cell(first);
        if paths_cell.is_empty()
            || first.trim().starts_with('<')
            || paths_cell.starts_with('<')
            || paths_cell.to_ascii_lowercase().starts_with("none:")
        {
            continue;
        }
        let paths: Vec<String> = paths_cell
            .split(',')
            .map(unwrap_cell)
            .filter(|s| !s.is_empty())
            .collect();
        let pat_raw = unwrap_cell(second).replace("\\|", "|");
        let pat_low = pat_raw.to_ascii_lowercase();
        let pattern = if second.trim().starts_with('<')
            || pat_raw.is_empty()
            || matches!(pat_low.as_str(), "-" | "—" | "none")
            || pat_low.starts_with("none:")
        {
            None
        } else {
            Some(pat_raw)
        };
        if !paths.is_empty() {
            rules.push(ExpectOutputRule { paths, pattern });
        }
    }
    rules
}

fn line_matches_any_pattern(lines: &[&str], patterns: &[&str]) -> bool {
    let compiled: Vec<Option<Regex>> = patterns.iter().map(|p| Regex::compile(p).ok()).collect();
    lines.iter().any(|line| {
        patterns.iter().zip(&compiled).any(|(raw, re)| {
            re.as_ref()
                .map_or_else(|| line.contains(raw), |r| r.is_match(line))
        })
    })
}

#[must_use]
pub fn evaluate_expect_outputs(root: &Path, explicit_base: Option<&str>) -> ExpectOutputsReport {
    let Some(base) = base_commit(root, explicit_base) else {
        return ExpectOutputsReport {
            base_missing: true,
            added: Vec::new(),
            altered: Vec::new(),
        };
    };
    let binding = git_run(root, &["show", &format!("{base}:docs/process/binding.md")])
        .or_else(|| fs::read_to_string(root.join("docs/process/binding.md")).ok())
        .unwrap_or_default();
    let rules = parse_expect_output_rules(&binding);
    if rules.is_empty() {
        return ExpectOutputsReport {
            base_missing: false,
            added: Vec::new(),
            altered: Vec::new(),
        };
    }
    let mut changed = BTreeSet::new();
    for p in git_run(root, &["diff", "--name-only", "--no-renames", "-z", &base])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
    {
        changed.insert(p.to_owned());
    }
    for p in git_run(root, &["ls-files", "--others", "--exclude-standard", "-z"])
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
    {
        changed.insert(p.to_owned());
    }
    let mut added = Vec::new();
    let mut altered = Vec::new();
    for path in changed {
        let matching: Vec<&ExpectOutputRule> = rules
            .iter()
            .filter(|r| r.paths.iter().any(|pat| glob_matches(pat, &path)))
            .collect();
        if matching.is_empty() {
            continue;
        }
        let patterns: Vec<&str> = matching
            .iter()
            .filter_map(|r| r.pattern.as_deref())
            .collect();
        let before_opt = git_run(root, &["show", &format!("{base}:{path}")]);
        if patterns.len() < matching.len() {
            if before_opt.is_some() {
                altered.push(path);
            } else {
                added.push(path);
            }
            continue;
        }
        let after_text = fs::read_to_string(root.join(&path)).unwrap_or_default();
        let after_lines: Vec<&str> = after_text.lines().collect();
        match before_opt {
            None => {
                if line_matches_any_pattern(&after_lines, &patterns) {
                    added.push(path);
                }
            }
            Some(before_text) => {
                let before_lines: Vec<&str> = before_text.lines().collect();
                let before_set: BTreeSet<&str> = before_lines.iter().copied().collect();
                let after_set: BTreeSet<&str> = after_lines.iter().copied().collect();
                let removed: Vec<&str> = before_lines
                    .iter()
                    .copied()
                    .filter(|l| !after_set.contains(l))
                    .collect();
                let inserted: Vec<&str> = after_lines
                    .iter()
                    .copied()
                    .filter(|l| !before_set.contains(l))
                    .collect();
                if line_matches_any_pattern(&removed, &patterns) {
                    altered.push(path);
                } else if line_matches_any_pattern(&inserted, &patterns) {
                    added.push(path);
                }
            }
        }
    }
    ExpectOutputsReport {
        base_missing: false,
        added,
        altered,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaultMode {
    Pass,
    Reset,
    Drop,
    Delay,
    CloseAfterBytes,
    PostCommitDrop,
}

impl FaultMode {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Reset => "reset",
            Self::Drop => "drop",
            Self::Delay => "delay",
            Self::CloseAfterBytes => "close_after_bytes",
            Self::PostCommitDrop => "post_commit_drop",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pass" => Some(Self::Pass),
            "reset" => Some(Self::Reset),
            "drop" => Some(Self::Drop),
            "delay" => Some(Self::Delay),
            "close_after_bytes" => Some(Self::CloseAfterBytes),
            "post_commit_drop" => Some(Self::PostCommitDrop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FaultProxyConfig {
    pub mode: FaultMode,
    pub delay_ms: u64,
    pub max_bytes: usize,
    pub trigger_pattern: String,
}

impl Default for FaultProxyConfig {
    fn default() -> Self {
        Self {
            mode: FaultMode::Pass,
            delay_ms: 0,
            max_bytes: 0,
            trigger_pattern: String::from("COMMIT"),
        }
    }
}

#[derive(Debug, Default)]
pub struct FaultProxyState {
    config: FaultProxyConfig,
    connections: u64,
    resets: u64,
    dropped: u64,
    forwarded_bytes: u64,
}

impl FaultProxyState {
    #[must_use]
    pub fn snapshot_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("mode"),
                JsonValue::Str(String::from(self.config.mode.as_str())),
            ),
            (
                String::from("delay_ms"),
                JsonValue::U64(self.config.delay_ms),
            ),
            (
                String::from("max_bytes"),
                JsonValue::U64(self.config.max_bytes as u64),
            ),
            (
                String::from("connections"),
                JsonValue::U64(self.connections),
            ),
            (String::from("resets"), JsonValue::U64(self.resets)),
            (String::from("dropped"), JsonValue::U64(self.dropped)),
            (
                String::from("forwarded_bytes"),
                JsonValue::U64(self.forwarded_bytes),
            ),
        ])
        .to_json()
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn update_from_json(&mut self, body: &str) -> Result<String, String> {
        let val = parse_json(body).map_err(|e| e.to_string())?;
        if val.as_object().is_none() {
            return Err(String::from("payload must be a JSON object"));
        }
        let mode_str = val
            .get("mode")
            .and_then(JsonValue::as_str)
            .unwrap_or("pass");
        let Some(mode) = FaultMode::parse(mode_str) else {
            return Err(String::from(
                "mode must be one of ['close_after_bytes', 'delay', 'drop', 'pass', 'post_commit_drop', 'reset']",
            ));
        };
        let delay_ms = match val.get("delay_ms") {
            None => 0,
            Some(v) => v.as_u64().ok_or_else(|| {
                String::from("delay_ms and max_bytes must be non-negative integers")
            })?,
        };
        let max_bytes = match val.get("max_bytes") {
            None => 0,
            Some(v) => usize::try_from(v.as_u64().ok_or_else(|| {
                String::from("delay_ms and max_bytes must be non-negative integers")
            })?)
            .unwrap_or(usize::MAX),
        };
        let trigger_pattern = val
            .get("pattern")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("COMMIT")
            .to_owned();
        self.config = FaultProxyConfig {
            mode,
            delay_ms,
            max_bytes,
            trigger_pattern,
        };
        Ok(self.snapshot_json())
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_host_port(spec: &str) -> Result<(String, u16), String> {
    let Some((host, port_str)) = spec.rsplit_once(':') else {
        return Err(format!("expected HOST:PORT, got '{spec}'"));
    };
    if host.is_empty() {
        return Err(format!("expected HOST:PORT, got '{spec}'"));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| format!("port out of range: '{port_str}'"))?;
    Ok((host.to_owned(), port))
}

fn lock_proxy(state: &Mutex<FaultProxyState>) -> std::sync::MutexGuard<'_, FaultProxyState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

const MAX_CONTROL_BYTES: usize = 8192;

fn rolling_trigger_hit(tail: &mut Vec<u8>, chunk: &[u8], pattern: &[u8]) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let mut window = Vec::with_capacity(tail.len() + chunk.len());
    window.extend_from_slice(tail);
    window.extend_from_slice(chunk);
    let keep = pattern.len().saturating_sub(1);
    let start = window.len().saturating_sub(keep);
    tail.clear();
    tail.extend_from_slice(&window[start..]);
    contains_subslice(&window, pattern)
}

fn pipe_tcp(
    mut src: TcpStream,
    mut dst: TcpStream,
    state: &Arc<Mutex<FaultProxyState>>,
    cfg: &FaultProxyConfig,
    enforce_limit: bool,
    armed: &Arc<AtomicBool>,
) {
    let mut buf = [0u8; 4096];
    let mut tail = Vec::new();
    let mut sent = 0usize;
    while let Ok(n) = src.read(&mut buf) {
        if n == 0 {
            break;
        }
        if cfg.mode == FaultMode::Delay && cfg.delay_ms > 0 {
            thread::sleep(Duration::from_millis(cfg.delay_ms));
        }
        if !enforce_limit && cfg.mode == FaultMode::PostCommitDrop && armed.load(Ordering::Acquire)
        {
            lock_proxy(state).dropped += 1;
            let _ = src.shutdown(Shutdown::Both);
            let _ = dst.shutdown(Shutdown::Both);
            return;
        }
        if enforce_limit && cfg.mode == FaultMode::CloseAfterBytes {
            let take = n.min(cfg.max_bytes.saturating_sub(sent));
            if take > 0 {
                let _ = dst.write_all(&buf[..take]);
                sent += take;
                lock_proxy(state).forwarded_bytes += take as u64;
            }
            if sent >= cfg.max_bytes {
                lock_proxy(state).resets += 1;
                let _ = src.shutdown(Shutdown::Both);
                let _ = dst.shutdown(Shutdown::Both);
                return;
            }
        } else {
            if enforce_limit
                && cfg.mode == FaultMode::PostCommitDrop
                && rolling_trigger_hit(&mut tail, &buf[..n], cfg.trigger_pattern.as_bytes())
            {
                armed.store(true, Ordering::Release);
            }
            let _ = dst.write_all(&buf[..n]);
            lock_proxy(state).forwarded_bytes += n as u64;
        }
    }
    let _ = dst.shutdown(Shutdown::Write);
}

#[allow(clippy::needless_pass_by_value)]
fn net_io_err(e: std::io::Error) -> String {
    e.to_string()
}

fn handle_tunnel_client(client: TcpStream, upstream: &str, state: &Arc<Mutex<FaultProxyState>>) {
    let cfg = {
        let mut s = lock_proxy(state);
        s.connections += 1;
        s.config.clone()
    };
    if cfg.mode == FaultMode::Reset {
        lock_proxy(state).resets += 1;
        let _ = client.shutdown(Shutdown::Both);
        return;
    }
    if cfg.mode == FaultMode::Drop {
        lock_proxy(state).dropped += 1;
        drop(client);
        return;
    }
    let Ok(up) = TcpStream::connect(upstream) else {
        lock_proxy(state).resets += 1;
        let _ = client.shutdown(Shutdown::Both);
        return;
    };
    let _ = up.try_clone().and_then(|up_r| {
        client.try_clone().map(|cli_w| {
            let st_down = Arc::clone(state);
            let cfg_down = cfg.clone();
            let armed = Arc::new(AtomicBool::new(false));
            let armed_down = Arc::clone(&armed);
            let down = thread::spawn(move || {
                pipe_tcp(up_r, cli_w, &st_down, &cfg_down, false, &armed_down);
            });
            pipe_tcp(client, up, state, &cfg, true, &armed);
            let _ = down.join();
        })
    });
}

fn write_http_json(stream: &mut TcpStream, code: u16, reason: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn content_length_end(data: &[u8]) -> Option<usize> {
    let pos = data.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&data[..pos]);
    let cl = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    pos.checked_add(4)?.checked_add(cl)
}

fn read_http_request(stream: &mut TcpStream) -> Result<String, &'static str> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let mut needed = None::<usize>;
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.len() > MAX_CONTROL_BYTES {
            return Err("control request exceeds 8192 bytes");
        }
        needed = needed.or_else(|| content_length_end(&data));
        if needed.is_some_and(|want| want > MAX_CONTROL_BYTES) {
            return Err("control request exceeds 8192 bytes");
        }
        if needed.is_some_and(|want| data.len() >= want) {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn handle_control_client(mut stream: TcpStream, state: &Arc<Mutex<FaultProxyState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let raw = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err(msg) => {
            let err_json = JsonValue::Object(vec![(
                String::from("error"),
                JsonValue::Str(msg.to_owned()),
            )])
            .to_json();
            write_http_json(&mut stream, 413, "Payload Too Large", &err_json);
            return;
        }
    };
    let first_line = raw.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let body = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    match (method, path) {
        ("GET", "/status") => {
            let snap = lock_proxy(state).snapshot_json();
            write_http_json(&mut stream, 200, "OK", &snap);
        }
        ("POST", "/mode") => match lock_proxy(state).update_from_json(body) {
            Ok(snap) => write_http_json(&mut stream, 200, "OK", &snap),
            Err(msg) => {
                let err_json =
                    JsonValue::Object(vec![(String::from("error"), JsonValue::Str(msg))]).to_json();
                write_http_json(&mut stream, 400, "Bad Request", &err_json);
            }
        },
        _ => write_http_json(&mut stream, 404, "Not Found", "{\"error\":\"not found\"}"),
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn run_fault_proxy(
    upstream: &str,
    listen: &str,
    control: &str,
    command: &[String],
    cwd: &Path,
) -> Result<i32, String> {
    let Some((prog, rest)) = command.split_first() else {
        return Err(String::from("needs a command after --"));
    };
    let proxy_listener = TcpListener::bind(listen).map_err(net_io_err)?;
    let ctrl_listener = TcpListener::bind(control).map_err(net_io_err)?;
    let proxy_addr = proxy_listener.local_addr().map_err(net_io_err)?;
    let ctrl_addr = ctrl_listener.local_addr().map_err(net_io_err)?;
    let _ = proxy_listener.set_nonblocking(true);
    let _ = ctrl_listener.set_nonblocking(true);

    let stop = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(FaultProxyState::default()));

    let stop_p = Arc::clone(&stop);
    let state_p = Arc::clone(&state);
    let up_str = upstream.to_owned();
    let proxy_thread = thread::spawn(move || {
        while !stop_p.load(Ordering::Relaxed) {
            match proxy_listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let st = Arc::clone(&state_p);
                    let up = up_str.clone();
                    thread::spawn(move || handle_tunnel_client(stream, &up, &st));
                }
                Err(_) => thread::sleep(Duration::from_millis(2)),
            }
        }
    });

    let stop_c = Arc::clone(&stop);
    let state_c = Arc::clone(&state);
    let ctrl_thread = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            match ctrl_listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let st = Arc::clone(&state_c);
                    thread::spawn(move || handle_control_client(stream, &st));
                }
                Err(_) => thread::sleep(Duration::from_millis(2)),
            }
        }
    });

    let status = Command::new(prog)
        .args(rest)
        .current_dir(cwd)
        .env("RATCHET_FAULT_PROXY_HOST", proxy_addr.ip().to_string())
        .env("RATCHET_FAULT_PROXY_PORT", proxy_addr.port().to_string())
        .env("RATCHET_FAULT_PROXY_ADDR", proxy_addr.to_string())
        .env("RATCHET_FAULT_PROXY_CONTROL", format!("http://{ctrl_addr}"))
        .status();

    stop.store(true, Ordering::Relaxed);
    let _ = proxy_thread.join();
    let _ = ctrl_thread.join();

    match status {
        Ok(st) => Ok(st.code().unwrap_or(1)),
        Err(err) => Err(format!("cannot run {prog}: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-pipe-utils-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        assert!(out.is_ok_and(|o| o.status.success()));
    }

    #[test]
    fn lane_classification_and_touches() {
        assert_eq!(lane_owed(&[]), None);
        assert_eq!(
            lane_owed(&[String::from("docs/adr/0001-x.md")]),
            Some(Vec::new())
        );
        assert_eq!(
            lane_owed(&[String::from("README.md"), String::from("CHANGELOG.md")]),
            Some(vec![String::from(
                "hooks/tests/test_cli_templates_and_skills.py"
            )])
        );
        assert_eq!(lane_owed(&[String::from("scripts/foo.py")]), None);

        let dir = temp_dir("lane");
        assert_eq!(lane_for(&dir, ""), "full");
        assert!(lane_touches(&dir, "", &[String::from("a.py")]));
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::write(dir.join("README.md"), "# init\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);
        git_ok(&dir, &["checkout", "-q", "-b", "doc"]);
        assert!(fs::create_dir_all(dir.join("docs/adr")).is_ok());
        assert!(fs::write(dir.join("docs/adr/0001-test.md"), "# ADR\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "adr"]);
        assert_eq!(lane_for(&dir, "main"), "pages");
        assert!(lane_touches(
            &dir,
            "main",
            &[String::from("docs/adr/0001-test.md")]
        ));
        assert!(!lane_touches(&dir, "main", &[String::from("other.py")]));

        assert!(fs::write(dir.join("README.md"), "# updated\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "readme"]);
        assert_eq!(
            lane_for(&dir, "main"),
            "pages hooks/tests/test_cli_templates_and_skills.py"
        );

        assert!(fs::write(dir.join("code.rs"), "fn main() {}\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "code"]);
        assert_eq!(lane_for(&dir, "main"), "full");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn questions_record_and_report_proposals() {
        assert!(!is_question_key(""));
        assert!(!is_question_key("-bad"));
        assert!(!is_question_key("bad-"));
        assert!(!is_question_key("Bad"));
        assert!(is_question_key("adopt.linter-choice"));

        let dir = temp_dir("questions");
        assert!(record_question(&dir, "Bad", "ok", "tooling", "yes").is_err());
        assert_eq!(question_proposals(&dir).len(), 0);
        for _ in 0..3 {
            assert!(record_question(&dir, "adopt", "use-ruff", "tooling", "yes").is_ok());
        }
        assert!(record_question(&dir, "adopt", "use-ruff", "tooling", "no").is_ok());
        assert_eq!(question_proposals(&dir).len(), 0);
        for _ in 0..3 {
            assert!(record_question(&dir, "adopt", "use-ruff", "tooling", "yes").is_ok());
            assert!(record_question(&dir, "adopt", "dir-q", "direction", "yes").is_ok());
        }
        let log = dir.join(QUESTIONS_LOG);
        let existing = fs::read_to_string(&log).unwrap_or_default();
        assert!(fs::write(&log, format!("{existing}malformed-row\n")).is_ok());
        let props = question_proposals(&dir);
        assert_eq!(props.len(), 1);
        assert!(props[0].contains("use-ruff"));

        assert!(
            fs::write(
                dir.join("AGENTS.md"),
                "## Standing answers\n- `use-ruff`: yes\n"
            )
            .is_ok()
        );
        assert_eq!(question_proposals(&dir).len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn timed_runs_normal_timeout_and_missing_commands() {
        assert_eq!(run_timed(&[], 1.0, 0.1).0, 2);
        let (ok_code, ok_msg) = run_timed(&[String::from("true")], 5.0, 0.1);
        assert_eq!(ok_code, 0);
        assert!(ok_msg.is_none());
        let (miss_code, miss_msg) = run_timed(&[String::from("__ratchet_no_such_bin__")], 1.0, 0.1);
        assert_eq!(miss_code, TIMED_NOT_FOUND_EXIT);
        assert!(miss_msg.is_some());
        let (to_code, to_msg) = run_timed(&[String::from("sleep"), String::from("5")], 0.05, 0.05);
        assert_eq!(to_code, TIMED_TIMEOUT_EXIT);
        assert!(to_msg.is_some_and(|m| m.contains("timed out")));
    }

    #[test]
    fn expect_outputs_classifies_whole_file_and_inline_rules() {
        let dir = temp_dir("expect");
        let no_git = evaluate_expect_outputs(&dir, None);
        assert!(no_git.base_missing);
        assert!(no_git.format_text().contains("no commit"));

        git_ok(&dir, &["init", "-q", "-b", "main"]);
        assert!(fs::create_dir_all(dir.join("docs/process")).is_ok());
        assert!(fs::write(
            dir.join("docs/process/binding.md"),
            "## Recorded outputs\n| Paths | Pattern |\n| --- | --- |\n| `<placeholder>` | `-` |\n| , | `-` |\n| `none: x` | `-` |\n| `snaps/*.snap` | `none` |\n| `tests/*.rs` | `expect_test!` |\n",
        ).is_ok());
        assert!(fs::create_dir_all(dir.join("snaps")).is_ok());
        assert!(fs::create_dir_all(dir.join("tests")).is_ok());
        assert!(fs::write(dir.join("snaps/a.snap"), "old\n").is_ok());
        assert!(fs::write(dir.join("tests/inline.rs"), "expect_test!(\"a\");\n").is_ok());
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        let clean = evaluate_expect_outputs(&dir, Some("HEAD"));
        assert_eq!(clean.format_text(), "expect-outputs: none\n");
        assert_eq!(clean.to_json(), "{\"added\":[],\"altered\":[]}");

        assert!(fs::write(dir.join("snaps/a.snap"), "new\n").is_ok());
        assert!(fs::write(dir.join("snaps/b.snap"), "brand-new\n").is_ok());
        assert!(fs::write(dir.join("tests/new_inline.rs"), "expect_test!(\"x\");\n").is_ok());
        assert!(fs::write(dir.join("tests/plain_new.rs"), "fn f() {}\n").is_ok());
        assert!(fs::write(dir.join("tests/inline.rs"), "expect_test!(\"b\");\n").is_ok());
        assert!(fs::write(dir.join("other.txt"), "unrelated\n").is_ok());
        let rep = evaluate_expect_outputs(&dir, Some("HEAD"));
        assert!(rep.added.contains(&String::from("snaps/b.snap")));
        assert!(rep.added.contains(&String::from("tests/new_inline.rs")));
        assert!(!rep.added.contains(&String::from("tests/plain_new.rs")));
        assert!(rep.altered.contains(&String::from("snaps/a.snap")));
        assert!(rep.altered.contains(&String::from("tests/inline.rs")));
        let txt = rep.format_text();
        assert!(txt.contains("added\tsnaps/b.snap"));
        assert!(txt.contains("altered\tsnaps/a.snap"));

        assert!(
            fs::write(
                dir.join("tests/inline.rs"),
                "expect_test!(\"a\");\nexpect_test!(\"extra\");\n"
            )
            .is_ok()
        );
        let rep2 = evaluate_expect_outputs(&dir, Some("HEAD"));
        assert!(rep2.added.contains(&String::from("tests/inline.rs")));

        assert!(
            fs::write(
                dir.join("tests/inline.rs"),
                "expect_test!(\"a\");\nfn helper() {}\n"
            )
            .is_ok()
        );
        let rep3 = evaluate_expect_outputs(&dir, Some("HEAD"));
        assert!(!rep3.added.contains(&String::from("tests/inline.rs")));

        assert!(fs::write(dir.join("docs/process/binding.md"), "# No table\n").is_ok());
        assert_eq!(parse_expect_output_rules("# No table\n").len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fault_proxy_parses_config_and_proxies_with_modes() {
        assert_eq!(
            parse_host_port("127.0.0.1:8080"),
            Ok((String::from("127.0.0.1"), 8080))
        );
        assert!(parse_host_port("no-colon").is_err());
        assert!(parse_host_port(":80").is_err());
        assert!(parse_host_port("127.0.0.1:99999").is_err());

        let mut st = FaultProxyState::default();
        assert!(st.update_from_json("not-json").is_err());
        assert!(st.update_from_json("[]").is_err());
        assert!(st.update_from_json("{\"mode\":\"bogus\"}").is_err());
        assert!(
            st.update_from_json("{\"mode\":\"delay\",\"delay_ms\":-1}")
                .is_err()
        );
        assert!(
            st.update_from_json("{\"mode\":\"close_after_bytes\",\"max_bytes\":-1}")
                .is_err()
        );
        assert!(st.update_from_json("{\"mode\":\"pass\"}").is_ok());
        assert!(st.update_from_json("{\"mode\":\"reset\"}").is_ok());
        assert!(st.update_from_json("{\"mode\":\"drop\"}").is_ok());
        assert!(
            st.update_from_json("{\"mode\":\"delay\",\"delay_ms\":1}")
                .is_ok()
        );
        assert!(
            st.update_from_json("{\"mode\":\"close_after_bytes\",\"max_bytes\":2}")
                .is_ok()
        );

        let echo_listener = TcpListener::bind("127.0.0.1:0");
        assert!(echo_listener.is_ok_and(|listener| {
            let up_addr = listener
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default();
            let stop_up = Arc::new(AtomicBool::new(false));
            let stop_up_t = Arc::clone(&stop_up);
            let _ = listener.set_nonblocking(true);
            let up_handle = thread::spawn(move || {
                while !stop_up_t.load(Ordering::Relaxed) {
                    if let Ok((mut s, _)) = listener.accept() {
                        let _ = s.set_nonblocking(false);
                        let mut b = [0u8; 64];
                        let n = s.read(&mut b).unwrap_or(0);
                        let _ = s.write_all(&b[..n]);
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            });

            let script = r#"
import json, os, socket, urllib.request
ctrl = os.environ["RATCHET_FAULT_PROXY_CONTROL"]
host = os.environ["RATCHET_FAULT_PROXY_HOST"]
port = int(os.environ["RATCHET_FAULT_PROXY_PORT"])
with urllib.request.urlopen(ctrl + "/status", timeout=10) as r:
    assert json.loads(r.read())["mode"] == "pass"
with socket.create_connection((host, port), timeout=10) as s:
    s.sendall(b"hello")
    assert s.recv(16) == b"hello"
for payload in [
    {"mode": "delay", "delay_ms": 1},
    {"mode": "close_after_bytes", "max_bytes": 0},
    {"mode": "close_after_bytes", "max_bytes": 10},
    {"mode": "close_after_bytes", "max_bytes": 2},
    {"mode": "reset"},
    {"mode": "drop"},
]:
    req = urllib.request.Request(ctrl + "/mode", data=json.dumps(payload).encode(), method="POST")
    with urllib.request.urlopen(req, timeout=10) as r:
        assert r.status == 200
    try:
        with socket.create_connection((host, port), timeout=10) as s:
            s.sendall(b"abcd")
            s.recv(16)
    except OSError:
        pass
try:
    urllib.request.urlopen(ctrl + "/missing", timeout=10)
except urllib.error.HTTPError as e:
    assert e.code == 404
try:
    req = urllib.request.Request(ctrl + "/mode", data=b"{bad", method="POST")
    urllib.request.urlopen(req, timeout=10)
except urllib.error.HTTPError as e:
    assert e.code == 400
"#;
            let code = run_fault_proxy(
                &up_addr,
                "127.0.0.1:0",
                "127.0.0.1:0",
                &[
                    String::from("python3"),
                    String::from("-c"),
                    String::from(script),
                ],
                Path::new("."),
            );
            stop_up.store(true, Ordering::Relaxed);
            let _ = up_handle.join();
            code == Ok(0)
        }));
        assert!(
            run_fault_proxy(
                "127.0.0.1:1",
                "bad-host:99999",
                "127.0.0.1:0",
                &[String::from("true")],
                Path::new(".")
            )
            .is_err()
        );
        let q_err_dir = temp_dir("q_io_err");
        let _ = fs::create_dir_all(q_err_dir.join(QUESTIONS_LOG));
        assert!(record_question(&q_err_dir, "adopt", "k", "direction", "no").is_err());
        let _ = fs::remove_dir_all(&q_err_dir);
        assert!(
            run_fault_proxy(
                "127.0.0.1:1",
                "127.0.0.1:0",
                "127.0.0.1:0",
                &[],
                Path::new(".")
            )
            .is_err()
        );
        assert!(
            run_fault_proxy(
                "127.0.0.1:1",
                "127.0.0.1:0",
                "127.0.0.1:0",
                &[String::from("__no_such_bin__")],
                Path::new(".")
            )
            .is_err()
        );

        let (term_code, _) = run_timed(&[String::from("sleep"), String::from("5")], 0.05, 1.0);
        assert_eq!(term_code, 124);
        let (zero_grace_code, _) =
            run_timed(&[String::from("sleep"), String::from("5")], 0.02, 0.0);
        assert_eq!(zero_grace_code, 124);
        let (kcode, _) = run_timed(
            &[
                String::from("sh"),
                String::from("-c"),
                String::from("trap '' TERM; sleep 5"),
            ],
            0.05,
            0.05,
        );
        assert_eq!(kcode, 124);
        #[cfg(unix)]
        {
            let (sig_code, _) = run_timed(
                &[
                    String::from("sh"),
                    String::from("-c"),
                    String::from("kill -9 $$"),
                ],
                2.0,
                0.1,
            );
            assert_eq!(sig_code, 137);
        }
        assert!(line_matches_any_pattern(
            &["foo [unclosed bar"],
            &["[unclosed"]
        ));
        assert!(!line_matches_any_pattern(&["xyz"], &["[unclosed"]));

        let empty_repo = temp_dir("expect_empty_rules");
        git_ok(&empty_repo, &["init", "-q"]);
        let _ = fs::write(empty_repo.join("a.txt"), "hi\n");
        git_ok(&empty_repo, &["add", "-A"]);
        git_ok(&empty_repo, &["commit", "-q", "-m", "init"]);
        let er = evaluate_expect_outputs(&empty_repo, Some("HEAD"));
        assert!(!er.base_missing && er.added.is_empty());
        let _ = fs::remove_dir_all(&empty_repo);

        // Unreachable upstream triggers ECONNREFUSED path in handle_tunnel_client
        let dead_port = TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok())
            .map_or(1, |a| a.port());
        let dead_addr = format!("127.0.0.1:{dead_port}");
        let probe_dead = r#"
import os, socket
host, port = os.environ["RATCHET_FAULT_PROXY_ADDR"].rsplit(":", 1)
try:
    with socket.create_connection((host, int(port)), timeout=2) as s:
        s.sendall(b"x")
        s.recv(4)
except OSError:
    pass
"#;
        let dead_code = run_fault_proxy(
            &dead_addr,
            "127.0.0.1:0",
            "127.0.0.1:0",
            &[
                String::from("python3"),
                String::from("-c"),
                String::from(probe_dead),
            ],
            Path::new("."),
        );
        assert_eq!(dead_code, Ok(0));
    }

    #[test]
    fn fault_proxy_post_commit_drop_catches_non_idempotent_retry() {
        let mut st = FaultProxyState::default();
        assert!(
            st.update_from_json("{\"mode\":\"post_commit_drop\",\"pattern\":\"COMMIT\"}")
                .is_ok()
        );
        assert_eq!(FaultMode::PostCommitDrop.as_str(), "post_commit_drop");

        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|listener| {
            let up_addr = listener
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default();
            let stop_up = Arc::new(AtomicBool::new(false));
            let stop_up_t = Arc::clone(&stop_up);
            let non_idem_commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let ni_t = Arc::clone(&non_idem_commits);
            let idem_commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let id_t = Arc::clone(&idem_commits);
            let _ = listener.set_nonblocking(true);
            let up_handle = thread::spawn(move || {
                let mut seen_keys = std::collections::BTreeSet::new();
                while !stop_up_t.load(Ordering::Relaxed) {
                    if let Ok((mut s, _)) = listener.accept() {
                        let _ = s.set_nonblocking(false);
                        let mut b = [0u8; 128];
                        let n = s.read(&mut b).unwrap_or(0);
                        let req = String::from_utf8_lossy(&b[..n]);
                        if req.starts_with("COMMIT:NONIDEM") {
                            ni_t.fetch_add(1, Ordering::SeqCst);
                            let _ = s.write_all(b"CommandComplete\n");
                        } else if let Some(key) = req.strip_prefix("COMMIT:IDEM:") {
                            if seen_keys.insert(key.trim().to_owned()) {
                                id_t.fetch_add(1, Ordering::SeqCst);
                            }
                            let _ = s.write_all(b"CommandComplete\n");
                        } else {
                            let _ = s.write_all(b"PONG\n");
                        }
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            });
            let script = r#"
import json, os, socket, urllib.request
ctrl = os.environ["RATCHET_FAULT_PROXY_CONTROL"]
host = os.environ["RATCHET_FAULT_PROXY_HOST"]
port = int(os.environ["RATCHET_FAULT_PROXY_PORT"])
def set_mode(mode):
    req = urllib.request.Request(ctrl + "/mode", data=json.dumps({"mode": mode}).encode(), method="POST")
    with urllib.request.urlopen(req, timeout=10) as r:
        assert r.status == 200
def send_commit(payload):
    with socket.create_connection((host, port), timeout=10) as s:
        s.sendall(payload.encode())
        return s.recv(64)
set_mode("post_commit_drop")
assert b"PONG" in send_commit("PING")
assert send_commit("COMMIT:NONIDEM") == b""
set_mode("pass")
assert b"CommandComplete" in send_commit("COMMIT:NONIDEM")
set_mode("post_commit_drop")
assert send_commit("COMMIT:IDEM:k1") == b""
set_mode("pass")
assert b"CommandComplete" in send_commit("COMMIT:IDEM:k1")
"#;
            let code = run_fault_proxy(
                &up_addr,
                "127.0.0.1:0",
                "127.0.0.1:0",
                &[
                    String::from("python3"),
                    String::from("-c"),
                    String::from(script),
                ],
                Path::new("."),
            );
            stop_up.store(true, Ordering::Relaxed);
            let _ = up_handle.join();
            code == Ok(0)
                && non_idem_commits.load(Ordering::SeqCst) == 2
                && idem_commits.load(Ordering::SeqCst) == 1
        }));
    }

    #[test]
    fn fault_proxy_control_reads_fragmented_http_body() {
        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|listener| {
            let addr = listener
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default();
            let state = Arc::new(Mutex::new(FaultProxyState::default()));
            let st_t = Arc::clone(&state);
            let srv = thread::spawn(move || {
                for _ in 0..2 {
                    let _ = listener
                        .accept()
                        .map(|(s, _)| handle_control_client(s, &st_t));
                }
            });
            let ok = TcpStream::connect(&addr).is_ok_and(|mut s| {
                let body = "{\"mode\":\"drop\"}";
                let head = format!(
                    "POST /mode HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.flush();
                thread::sleep(Duration::from_millis(20));
                let _ = s.write_all(body.as_bytes());
                let _ = s.flush();
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                resp.contains("\"mode\":\"drop\"")
            });
            let _ = TcpStream::connect(&addr).map(|s| s.shutdown(Shutdown::Both));
            let _ = srv.join();
            ok
        }));
    }

    #[test]
    fn fault_proxy_hardens_content_length_413_and_split_trigger() {
        assert_eq!(
            content_length_end(
                b"POST /mode HTTP/1.1\r\nContent-Length: 99999999999999999999999999999\r\n\r\n"
            ),
            Some(
                b"POST /mode HTTP/1.1\r\nContent-Length: 99999999999999999999999999999\r\n\r\n"
                    .len()
            )
        );
        let max_hdr = format!(
            "POST /mode HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            usize::MAX
        );
        assert_eq!(content_length_end(max_hdr.as_bytes()), None);

        let mut tail = Vec::new();
        assert!(!rolling_trigger_hit(&mut tail, b"hello", b""));
        assert!(!rolling_trigger_hit(&mut tail, b"COM", b"COMMIT"));
        assert!(rolling_trigger_hit(&mut tail, b"MIT:NONIDEM", b"COMMIT"));

        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|listener| {
            let addr = listener
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default();
            let state = Arc::new(Mutex::new(FaultProxyState::default()));
            let st_t = Arc::clone(&state);
            let srv = thread::spawn(move || {
                for _ in 0..2 {
                    let _ = listener
                        .accept()
                        .map(|(s, _)| handle_control_client(s, &st_t));
                }
            });
            let ok_cl = TcpStream::connect(&addr).is_ok_and(|mut s| {
                let _ = s.write_all(b"POST /mode HTTP/1.1\r\nContent-Length: 9000\r\n\r\n");
                let _ = s.flush();
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                resp.contains("413 Payload Too Large")
            });
            let ok_raw = TcpStream::connect(&addr).is_ok_and(|mut s| {
                let big = vec![b'a'; MAX_CONTROL_BYTES + 16];
                let _ = s.write_all(&big);
                let _ = s.flush();
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                resp.contains("413 Payload Too Large")
            });
            let _ = srv.join();
            ok_cl && ok_raw
        }));

        assert!(TcpListener::bind("127.0.0.1:0").is_ok_and(|up_l| {
            let up_addr = up_l.local_addr().map(|a| a.to_string()).unwrap_or_default();
            let up_t = thread::spawn(move || {
                let _ = up_l.accept().map(|(mut s, _)| {
                    let mut buf = [0u8; 64];
                    let _ = s.read(&mut buf);
                    thread::sleep(Duration::from_millis(20));
                    let _ = s.read(&mut buf);
                    let _ = s.write_all(b"CommandComplete\n");
                });
            });
            let mut st = FaultProxyState::default();
            let _ = st.update_from_json("{\"mode\":\"post_commit_drop\"}");
            let state = Arc::new(Mutex::new(st));
            let ok = TcpListener::bind("127.0.0.1:0").is_ok_and(|px_l| {
                let px_addr = px_l.local_addr().map(|a| a.to_string()).unwrap_or_default();
                let st_t = Arc::clone(&state);
                let px_t = thread::spawn(move || {
                    let _ = px_l
                        .accept()
                        .map(|(cli, _)| handle_tunnel_client(cli, &up_addr, &st_t));
                });
                let got_drop = TcpStream::connect(&px_addr).is_ok_and(|mut s| {
                    let _ = s.write_all(b"COM");
                    let _ = s.flush();
                    thread::sleep(Duration::from_millis(10));
                    let _ = s.write_all(b"MIT:NONIDEM");
                    let _ = s.flush();
                    let mut resp = Vec::new();
                    let _ = s.read_to_end(&mut resp);
                    resp.is_empty()
                });
                let _ = px_t.join();
                got_drop && lock_proxy(&state).dropped == 1
            });
            let _ = up_t.join();
            ok
        }));
    }
}
