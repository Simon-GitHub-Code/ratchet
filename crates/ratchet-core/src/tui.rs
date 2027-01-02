use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as IoWrite;
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::config::{CONFIG_FILENAME, RatchetConfig};
use crate::daemon::{DaemonCacheDisk, cache_path_for_repo, default_socket_path, query_status};
use crate::json::{JsonValue, parse_json};
use crate::telemetry::parse_timestamp_str;
use crate::toml::{TomlValue, parse_toml};

const MAX_GUARD_DECISIONS: usize = 10;
const BAR_WIDTH: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct GateTimingRow {
    pub name: String,
    pub seconds: f64,
    pub status: String,
    pub source: String,
    pub ceiling_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CeilingHeadroomRow {
    pub name: String,
    pub elapsed_seconds: f64,
    pub ceiling_seconds: f64,
    pub pct_used: f64,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CachePanelStats {
    pub daemon_running: bool,
    pub pid: u32,
    pub cache_entries: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub hit_rate: f64,
    pub prewarmed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedItem {
    pub rule: String,
    pub path: String,
    pub problem: String,
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardDecisionRow {
    pub timestamp: String,
    pub event: String,
    pub target: String,
    pub decision: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TuiSnapshot {
    pub repo: String,
    pub timings: Vec<GateTimingRow>,
    pub ceilings: Vec<CeilingHeadroomRow>,
    pub cache: CachePanelStats,
    pub owed: Vec<OwedItem>,
    pub guard_decisions: Vec<GuardDecisionRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiOptions {
    pub once: bool,
    pub json: bool,
    pub ansi: bool,
    pub interval_ms: u64,
    pub max_frames: usize,
}

impl Default for TuiOptions {
    fn default() -> Self {
        Self {
            once: false,
            json: false,
            ansi: true,
            interval_ms: 500,
            max_frames: 0,
        }
    }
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

fn push_timing_rows(
    path: &Path,
    from_telemetry: bool,
    seq: &mut usize,
    entries: &mut Vec<(u64, usize, GateTimingRow)>,
) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let source = if from_telemetry {
        "telemetry.jsonl"
    } else {
        "timing.jsonl"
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
        let dur_field = if from_telemetry {
            "duration_s"
        } else {
            "seconds"
        };
        let seconds = val
            .get(dur_field)
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0);
        let status = val
            .get("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let ceiling_seconds = val.get("ceiling").and_then(JsonValue::as_f64);
        let ts = extract_entry_ts(&val);
        entries.push((
            ts,
            *seq,
            GateTimingRow {
                name: key.to_owned(),
                seconds,
                status,
                source: String::from(source),
                ceiling_seconds,
            },
        ));
        *seq += 1;
    }
}

fn load_timing_jsonl(root: &Path) -> BTreeMap<String, GateTimingRow> {
    let mut entries = Vec::new();
    let mut seq = 0;
    push_timing_rows(
        &root.join(".ratchet/timing.jsonl"),
        false,
        &mut seq,
        &mut entries,
    );
    push_timing_rows(
        &root.join(".ratchet/telemetry.jsonl"),
        true,
        &mut seq,
        &mut entries,
    );
    entries.sort_by_key(|(ts, idx, _)| (*ts, *idx));
    let mut rows = BTreeMap::new();
    for (_, _, row) in entries {
        rows.insert(row.name.clone(), row);
    }
    rows
}

fn load_ceilings_map(root: &Path) -> BTreeMap<String, f64> {
    let mut map = BTreeMap::new();
    if let Ok(text) = fs::read_to_string(root.join("quality/thresholds.toml"))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(seconds_tbl) = parsed
            .get("ceilings")
            .and_then(|c| c.get("seconds"))
            .and_then(TomlValue::as_table)
    {
        for (k, v) in seconds_tbl {
            if let Some(n) = v.as_f64() {
                map.insert(k.clone(), n);
            }
        }
    }
    if let Ok(cfg) = RatchetConfig::load(&root.join(CONFIG_FILENAME)) {
        if let Some(v) = cfg.ceilings.tier0_seconds {
            map.insert(String::from("tier0"), v);
        }
        if let Some(v) = cfg.ceilings.tier1_seconds {
            map.insert(String::from("tier1"), v);
        }
        if let Some(v) = cfg.ceilings.tier2_seconds {
            map.insert(String::from("tier2"), v);
        }
        for (k, v) in cfg.ceilings.per_gate {
            map.insert(k, v);
        }
    }
    map
}

fn load_owed_items(root: &Path) -> Vec<OwedItem> {
    let Ok(text) = fs::read_to_string(root.join("quality/owed.toml")) else {
        return Vec::new();
    };
    let Ok(parsed) = parse_toml(&text) else {
        return Vec::new();
    };
    let Some(items) = parsed.get("owed").and_then(TomlValue::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(tbl) = item.as_table() else {
            continue;
        };
        let rule = tbl
            .get("rule")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let path = tbl
            .get("path")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let problem = tbl
            .get("problem")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let since = tbl
            .get("since")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        if !rule.is_empty() || !path.is_empty() {
            out.push(OwedItem {
                rule,
                path,
                problem,
                since,
            });
        }
    }
    out
}

fn load_guard_decisions(root: &Path) -> Vec<GuardDecisionRow> {
    let mut rows = Vec::new();
    if let Ok(text) = fs::read_to_string(root.join(".ratchet/events.tsv")) {
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\t').collect();
            if idx == 0 && parts.first().copied() == Some("date") {
                continue;
            }
            if parts.len() >= 4 {
                rows.push(GuardDecisionRow {
                    timestamp: parts[0].to_owned(),
                    event: parts[1].to_owned(),
                    target: parts[2].to_owned(),
                    decision: parts[3].to_owned(),
                });
            }
        }
    }
    if let Ok(text) = fs::read_to_string(root.join(".ratchet/guard-decisions.jsonl")) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = parse_json(trimmed) {
                rows.push(GuardDecisionRow {
                    timestamp: val
                        .get("timestamp")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("-")
                        .to_owned(),
                    event: val
                        .get("event")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("guard")
                        .to_owned(),
                    target: val
                        .get("target")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("-")
                        .to_owned(),
                    decision: val
                        .get("decision")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("allow")
                        .to_owned(),
                });
            }
        }
    }
    if rows.len() > MAX_GUARD_DECISIONS {
        rows.drain(0..(rows.len() - MAX_GUARD_DECISIONS));
    }
    rows
}

fn ceiling_status(pct_used: f64) -> String {
    if pct_used > 100.0 {
        String::from("OVER")
    } else if pct_used >= 80.0 {
        String::from("WARN")
    } else {
        String::from("OK")
    }
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn collect_snapshot(root: &Path, socket_override: Option<&Path>) -> TuiSnapshot {
    let sock = socket_override.map_or_else(|| default_socket_path(root), Path::to_path_buf);
    let mut timing_map = load_timing_jsonl(root);
    let ceiling_map = load_ceilings_map(root);

    let cache = if let Ok(live) = query_status(&sock) {
        for g in &live.gates {
            let secs = (g.duration_ms as f64) / 1000.0;
            let status = if g.passed {
                String::from("pass")
            } else {
                String::from("failed")
            };
            timing_map.insert(
                g.name.clone(),
                GateTimingRow {
                    name: g.name.clone(),
                    seconds: secs,
                    status,
                    source: String::from("ratchetd"),
                    ceiling_seconds: ceiling_map.get(&g.name).copied(),
                },
            );
        }
        CachePanelStats {
            daemon_running: live.running,
            pid: live.pid,
            cache_entries: live.cache_entries,
            cache_hits: live.cache_hits,
            cache_misses: live.cache_misses,
            hit_rate: live.hit_rate,
            prewarmed: live.prewarmed,
        }
    } else {
        let disk = DaemonCacheDisk::load(&cache_path_for_repo(root));
        CachePanelStats {
            daemon_running: false,
            pid: 0,
            cache_entries: u64::try_from(disk.entries.len()).unwrap_or(u64::MAX),
            cache_hits: disk.cache_hits,
            cache_misses: disk.cache_misses,
            hit_rate: disk.hit_rate(),
            prewarmed: disk.prewarmed,
        }
    };

    for row in timing_map.values_mut() {
        if row.ceiling_seconds.is_none() {
            row.ceiling_seconds = ceiling_map.get(&row.name).copied();
        }
    }

    let mut ceilings = Vec::new();
    for (name, limit) in &ceiling_map {
        let elapsed = timing_map.get(name).map_or(0.0, |r| r.seconds);
        let pct_used = if *limit > 0.0 {
            (elapsed / *limit) * 100.0
        } else {
            0.0
        };
        ceilings.push(CeilingHeadroomRow {
            name: name.clone(),
            elapsed_seconds: elapsed,
            ceiling_seconds: *limit,
            pct_used,
            status: ceiling_status(pct_used),
        });
    }

    TuiSnapshot {
        repo: root.display().to_string(),
        timings: timing_map.into_values().collect(),
        ceilings,
        cache,
        owed: load_owed_items(root),
        guard_decisions: load_guard_decisions(root),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn render_bar(value: f64, max_value: f64) -> String {
    let ratio = if max_value <= 0.0 {
        0.0
    } else {
        (value / max_value).clamp(0.0, 1.0)
    };
    let filled = (ratio * (BAR_WIDTH as f64)).round() as usize;
    let empty = BAR_WIDTH.saturating_sub(filled);
    format!("[{}{}]", "#".repeat(filled), ".".repeat(empty))
}

fn heading(title: &str, ansi: bool) -> String {
    if ansi {
        format!("\x1b[1;36m== {title} ==\x1b[0m")
    } else {
        format!("== {title} ==")
    }
}

impl TuiSnapshot {
    #[must_use]
    pub fn render_text(&self, ansi: bool) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Ratchet Dashboard — {}", self.repo);

        let _ = writeln!(out, "\n{}", heading("1. Live Gate Gantt / Timings", ansi));
        if self.timings.is_empty() {
            let _ = writeln!(out, "  (no gate timings recorded)");
        } else {
            let max_s = self
                .timings
                .iter()
                .map(|t| t.seconds)
                .fold(0.0_f64, f64::max)
                .max(0.001);
            for row in &self.timings {
                let bar = render_bar(row.seconds, max_s);
                let _ = writeln!(
                    out,
                    "  {:<20} {bar} {:>6.2}s  {:<10} ({})",
                    row.name, row.seconds, row.status, row.source
                );
            }
        }

        let _ = writeln!(out, "\n{}", heading("2. Ceiling Headroom", ansi));
        if self.ceilings.is_empty() {
            let _ = writeln!(out, "  (no ceilings configured)");
        } else {
            for row in &self.ceilings {
                let bar = render_bar(row.elapsed_seconds, row.ceiling_seconds);
                let _ = writeln!(
                    out,
                    "  {:<20} {bar} {:>6.2}s / {:>6.2}s ({:>5.1}%) {}",
                    row.name, row.elapsed_seconds, row.ceiling_seconds, row.pct_used, row.status
                );
            }
        }

        let _ = writeln!(out, "\n{}", heading("3. Cache Hit Rates", ansi));
        let daemon_state = if self.cache.daemon_running {
            format!("running (pid={})", self.cache.pid)
        } else {
            String::from("stopped")
        };
        let _ = writeln!(
            out,
            "  daemon: {daemon_state} | entries={} hits={} misses={} hit_rate={:.1}% prewarmed={}",
            self.cache.cache_entries,
            self.cache.cache_hits,
            self.cache.cache_misses,
            self.cache.hit_rate * 100.0,
            self.cache.prewarmed
        );

        let _ = writeln!(out, "\n{}", heading("4. Active Owed Items", ansi));
        if self.owed.is_empty() {
            let _ = writeln!(out, "  none");
        } else {
            for item in &self.owed {
                let _ = writeln!(
                    out,
                    "  [{}] {} — {} (since {})",
                    item.rule, item.path, item.problem, item.since
                );
            }
        }

        let _ = writeln!(out, "\n{}", heading("5. Live Guard Decisions", ansi));
        if self.guard_decisions.is_empty() {
            let _ = writeln!(out, "  (no guard decisions recorded)");
        } else {
            for row in &self.guard_decisions {
                let _ = writeln!(
                    out,
                    "  {}  {:<10}  {:<24}  {}",
                    row.timestamp, row.event, row.target, row.decision
                );
            }
        }

        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let timings = self
            .timings
            .iter()
            .map(|r| {
                let ceiling_val = r
                    .ceiling_seconds
                    .map_or(JsonValue::Null, |c| JsonValue::Float(format!("{c:.3}")));
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(r.name.clone())),
                    (
                        String::from("seconds"),
                        JsonValue::Float(format!("{:.3}", r.seconds)),
                    ),
                    (String::from("status"), JsonValue::Str(r.status.clone())),
                    (String::from("source"), JsonValue::Str(r.source.clone())),
                    (String::from("ceiling_seconds"), ceiling_val),
                ])
            })
            .collect();
        let ceilings = self
            .ceilings
            .iter()
            .map(|c| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(c.name.clone())),
                    (
                        String::from("elapsed_seconds"),
                        JsonValue::Float(format!("{:.3}", c.elapsed_seconds)),
                    ),
                    (
                        String::from("ceiling_seconds"),
                        JsonValue::Float(format!("{:.3}", c.ceiling_seconds)),
                    ),
                    (
                        String::from("pct_used"),
                        JsonValue::Float(format!("{:.1}", c.pct_used)),
                    ),
                    (String::from("status"), JsonValue::Str(c.status.clone())),
                ])
            })
            .collect();
        let cache = JsonValue::Object(vec![
            (
                String::from("daemon_running"),
                JsonValue::Bool(self.cache.daemon_running),
            ),
            (
                String::from("pid"),
                JsonValue::U64(u64::from(self.cache.pid)),
            ),
            (
                String::from("cache_entries"),
                JsonValue::U64(self.cache.cache_entries),
            ),
            (
                String::from("cache_hits"),
                JsonValue::U64(self.cache.cache_hits),
            ),
            (
                String::from("cache_misses"),
                JsonValue::U64(self.cache.cache_misses),
            ),
            (
                String::from("hit_rate"),
                JsonValue::Float(format!("{:.4}", self.cache.hit_rate)),
            ),
            (
                String::from("prewarmed"),
                JsonValue::U64(self.cache.prewarmed),
            ),
        ]);
        let owed = self
            .owed
            .iter()
            .map(|o| {
                JsonValue::Object(vec![
                    (String::from("rule"), JsonValue::Str(o.rule.clone())),
                    (String::from("path"), JsonValue::Str(o.path.clone())),
                    (String::from("problem"), JsonValue::Str(o.problem.clone())),
                    (String::from("since"), JsonValue::Str(o.since.clone())),
                ])
            })
            .collect();
        let decisions = self
            .guard_decisions
            .iter()
            .map(|d| {
                JsonValue::Object(vec![
                    (
                        String::from("timestamp"),
                        JsonValue::Str(d.timestamp.clone()),
                    ),
                    (String::from("event"), JsonValue::Str(d.event.clone())),
                    (String::from("target"), JsonValue::Str(d.target.clone())),
                    (String::from("decision"), JsonValue::Str(d.decision.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("repo"), JsonValue::Str(self.repo.clone())),
            (String::from("timings"), JsonValue::Array(timings)),
            (String::from("ceilings"), JsonValue::Array(ceilings)),
            (String::from("cache"), cache),
            (String::from("owed"), JsonValue::Array(owed)),
            (String::from("guard_decisions"), JsonValue::Array(decisions)),
        ])
        .to_json()
    }
}

#[must_use]
pub const fn effective_frame_limit(options: &TuiOptions) -> usize {
    if options.once {
        1
    } else if options.max_frames > 0 {
        options.max_frames
    } else {
        usize::MAX
    }
}

pub fn run_tui_loop(
    root: &Path,
    socket_override: Option<&Path>,
    options: &TuiOptions,
    stdout: &mut dyn IoWrite,
) -> bool {
    let limit = effective_frame_limit(options);
    for frame in 0..limit {
        let snap = collect_snapshot(root, socket_override);
        if options.json {
            if writeln!(stdout, "{}", snap.to_json()).is_err() {
                return false;
            }
        } else {
            if options.ansi && !options.once {
                let _ = write!(stdout, "\x1b[2J\x1b[H");
            }
            if write!(stdout, "{}", snap.render_text(options.ansi)).is_err() {
                return false;
            }
        }
        let _ = stdout.flush();
        if frame + 1 < limit {
            thread::sleep(Duration::from_millis(options.interval_ms));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::daemon::{
        DaemonCheckRequest, DaemonConfig, check_via_daemon, start_daemon_background,
    };

    use super::{TuiOptions, collect_snapshot, effective_frame_limit, render_bar, run_tui_loop};

    fn temp_repo(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-tui-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        let _ = full.parent().map(fs::create_dir_all);
        let _ = fs::write(full, content);
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn renders_all_five_panels_in_text_ansi_and_json() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_repo("full");
        write_file(
            &dir,
            "ratchet.toml",
            r#"
[project]
name = "tui-demo"
schema_version = 1

[ceilings]
tier0_seconds = 10
tier1_seconds = 20
tier2_seconds = 60

[ceilings.per_gate]
lint = 5
zero_cap = 0

[[gate]]
name = "live-gate"
tier = "0"
command = "echo ok"

[[gate]]
name = "live-fail"
tier = "0"
command = "exit 1"
"#,
        );
        write_file(
            &dir,
            "quality/thresholds.toml",
            "[ceilings.seconds]\ntier0 = 15\nslow = 2\nignored = \"x\"\n",
        );
        write_file(
            &dir,
            ".ratchet/timing.jsonl",
            concat!(
                "\n",
                "{invalid}\n",
                "{\"no_key\":1}\n",
                "{\"key\":\"lint\",\"seconds\":4.5,\"status\":\"ok\"}\n",
                "{\"key\":\"slow\",\"seconds\":3.0,\"status\":\"over\",\"ceiling\":2.0}\n",
                "{\"key\":\"tier0\",\"seconds\":1.0,\"status\":\"ok\"}\n"
            ),
        );
        write_file(
            &dir,
            "quality/owed.toml",
            concat!(
                "[[owed]]\n",
                "rule = \"comments\"\n",
                "path = \"scripts/a.py\"\n",
                "problem = \"clean up\"\n",
                "since = \"0.27.0\"\n",
                "[[owed]]\n",
                "problem = \"empty\"\n"
            ),
        );
        let mut events = String::from("date\tevent\tsign\tanswer\n\nshort\n");
        for idx in 0..12 {
            let _ = writeln!(events, "2026-12-01\tguard\tpath/{idx}.rs\tdeny");
        }
        write_file(&dir, ".ratchet/events.tsv", &events);
        write_file(
            &dir,
            ".ratchet/guard-decisions.jsonl",
            "\n{bad}\n{\"timestamp\":\"2026-12-10T00:00:00Z\",\"event\":\"pre-tool\",\"target\":\"guards/manifest.toml\",\"decision\":\"deny\"}\n",
        );

        let mut seeded = crate::daemon::DaemonCacheDisk::default();
        seeded.record_entry(crate::daemon::CachedGateEntry {
            gate_name: String::from("seeded-fail"),
            tier: String::from("0"),
            command: String::from("false"),
            command_hash: String::from("h"),
            input_fingerprint: String::from("fp"),
            passed: false,
            exit_code: 1,
            duration_ms: 2,
            stdout: String::new(),
            stderr: String::new(),
        });
        seeded.save(&crate::daemon::cache_path_for_repo(&dir));

        let sock = dir.join(".ratchet/tui.sock");
        let cfg = DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            debounce_ms: crate::daemon::DEFAULT_DEBOUNCE_MS,
            watch: false,
        };
        let handle = start_daemon_background(cfg)?;
        let _ = check_via_daemon(
            &sock,
            &DaemonCheckRequest {
                tiers: vec![String::from("0")],
                stream: true,
                ..DaemonCheckRequest::default()
            },
            &mut |_, _, _| {},
        );

        let snap = collect_snapshot(&dir, Some(&sock));
        assert!(snap.cache.daemon_running);
        assert_eq!(snap.owed.len(), 1);
        assert_eq!(snap.guard_decisions.len(), 10);

        let plain = snap.render_text(false);
        assert!(plain.contains("1. Live Gate Gantt / Timings"));
        assert!(plain.contains("2. Ceiling Headroom"));
        assert!(plain.contains("3. Cache Hit Rates"));
        assert!(plain.contains("4. Active Owed Items"));
        assert!(plain.contains("5. Live Guard Decisions"));
        assert!(plain.contains("live-gate"));
        assert!(plain.contains("WARN"));
        assert!(plain.contains("OVER"));
        assert!(plain.contains("comments"));
        assert!(plain.contains("guards/manifest.toml"));

        let ansi = snap.render_text(true);
        assert!(ansi.contains("\x1b[1;36m"));

        let json = snap.to_json();
        assert!(json.contains("\"timings\":["));
        assert!(json.contains("\"ceilings\":["));
        assert!(json.contains("\"cache\":{"));
        assert!(json.contains("\"owed\":["));
        assert!(json.contains("\"guard_decisions\":["));

        let mut buf = Vec::new();
        let multi_opts = TuiOptions {
            once: false,
            json: false,
            ansi: true,
            interval_ms: 1,
            max_frames: 2,
        };
        assert!(run_tui_loop(&dir, Some(&sock), &multi_opts, &mut buf));
        let rendered = String::from_utf8(buf).unwrap_or_default();
        assert!(rendered.contains("\x1b[2J\x1b[H"));

        let mut json_buf = Vec::new();
        let json_opts = TuiOptions {
            once: true,
            json: true,
            ansi: false,
            interval_ms: 1,
            max_frames: 0,
        };
        assert!(run_tui_loop(&dir, Some(&sock), &json_opts, &mut json_buf));
        assert!(
            String::from_utf8(json_buf)
                .unwrap_or_default()
                .contains("\"daemon_running\":true")
        );

        let mut ansi_once = Vec::new();
        let ansi_once_opts = TuiOptions {
            once: true,
            json: false,
            ansi: true,
            interval_ms: 1,
            max_frames: 0,
        };
        assert!(run_tui_loop(
            &dir,
            Some(&sock),
            &ansi_once_opts,
            &mut ansi_once
        ));

        let mut failing = FailingWriter;
        assert!(failing.flush().is_ok());
        assert!(!run_tui_loop(&dir, Some(&sock), &json_opts, &mut failing));
        assert!(!run_tui_loop(&dir, Some(&sock), &multi_opts, &mut failing));

        handle.stop();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn handles_empty_repo_stopped_daemon_and_edge_cases() {
        let dir = temp_repo("empty");
        let missing_sock = dir.join("missing.sock");
        let default_snap = collect_snapshot(&dir, None);
        assert!(!default_snap.cache.daemon_running);
        let snap = collect_snapshot(&dir, Some(&missing_sock));
        assert!(!snap.cache.daemon_running);
        assert_eq!(snap.timings.len(), 0);
        assert_eq!(snap.ceilings.len(), 0);
        assert_eq!(snap.owed.len(), 0);
        assert_eq!(snap.guard_decisions.len(), 0);

        let text = snap.render_text(false);
        assert!(text.contains("(no gate timings recorded)"));
        assert!(text.contains("(no ceilings configured)"));
        assert!(text.contains("daemon: stopped"));
        assert!(text.contains("  none"));
        assert!(text.contains("(no guard decisions recorded)"));
        assert_eq!(render_bar(1.0, 0.0), "[....................]");

        let defaults = TuiOptions::default();
        assert!(!defaults.once);
        assert!(defaults.ansi);
        assert_eq!(effective_frame_limit(&defaults), usize::MAX);

        write_file(
            &dir,
            "ratchet.toml",
            "[project]\nname = \"minimal\"\nschema_version = 1\n",
        );
        assert_eq!(
            collect_snapshot(&dir, Some(&missing_sock)).ceilings.len(),
            0
        );

        write_file(&dir, "quality/owed.toml", "= broken\n");
        assert_eq!(collect_snapshot(&dir, Some(&missing_sock)).owed.len(), 0);
        write_file(&dir, "quality/owed.toml", "other = 1\n");
        assert_eq!(collect_snapshot(&dir, Some(&missing_sock)).owed.len(), 0);
        write_file(&dir, "quality/owed.toml", "owed = [123]\n");
        assert_eq!(collect_snapshot(&dir, Some(&missing_sock)).owed.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_gate_timings_from_telemetry_jsonl_when_timing_absent_or_older() {
        let dir = temp_repo("telemetry-fallback");
        let missing_sock = dir.join("missing.sock");
        write_file(
            &dir,
            ".ratchet/telemetry.jsonl",
            concat!(
                "\n{bad-json}\n",
                "{\"version\":1,\"ts\":1780000000,\"kind\":\"bite_run\",\"repo\":\"demo\",\"gate\":\"ignored\",\"bite\":\"b1\",\"passed\":true,\"duration_s\":1.0}\n",
                "{\"version\":1,\"ts\":1780000010,\"kind\":\"gate_run\",\"repo\":\"demo\",\"gate\":\"\",\"status\":\"pass\",\"duration_s\":1.0}\n",
                "{\"version\":1,\"ts\":1780000100,\"kind\":\"gate_run\",\"repo\":\"demo\",\"gate\":\"lint\",\"status\":\"pass\",\"duration_s\":1.25}\n",
                "{\"version\":1,\"ts\":1780000200,\"kind\":\"gate_run\",\"repo\":\"demo\",\"gate\":\"test\",\"status\":\"fail\",\"duration_s\":3.5}\n"
            ),
        );

        let snap = collect_snapshot(&dir, Some(&missing_sock));
        assert_eq!(snap.timings.len(), 2);
        let lint = snap.timings.iter().find(|r| r.name == "lint");
        assert!(lint.is_some_and(|r| {
            r.status == "pass" && (r.seconds - 1.25).abs() < 1e-6 && r.source == "telemetry.jsonl"
        }));
        let test_row = snap.timings.iter().find(|r| r.name == "test");
        assert!(test_row.is_some_and(|r| {
            r.status == "fail" && (r.seconds - 3.5).abs() < 1e-6 && r.source == "telemetry.jsonl"
        }));

        write_file(
            &dir,
            ".ratchet/timing.jsonl",
            concat!(
                "{\"key\":\"lint\",\"seconds\":5.0,\"status\":\"failed\",\"at\":\"2026-03-01T10:00:00Z\"}\n",
                "{\"key\":\"types\",\"seconds\":0.5,\"status\":\"ok\",\"at\":\"2026-07-01T00:00:00Z\"}\n"
            ),
        );
        write_file(
            &dir,
            ".ratchet/telemetry.jsonl",
            concat!(
                "{\"version\":1,\"ts\":1780000100,\"kind\":\"gate_run\",\"repo\":\"demo\",\"gate\":\"lint\",\"status\":\"pass\",\"duration_s\":1.1}\n",
                "{\"version\":1,\"ts\":1700000000,\"kind\":\"gate_run\",\"repo\":\"demo\",\"gate\":\"types\",\"status\":\"fail\",\"duration_s\":2.0}\n"
            ),
        );

        let merged = collect_snapshot(&dir, Some(&missing_sock));
        let merged_lint = merged.timings.iter().find(|r| r.name == "lint");
        assert!(merged_lint.is_some_and(|r| {
            r.status == "pass" && (r.seconds - 1.1).abs() < 1e-6 && r.source == "telemetry.jsonl"
        }));
        let merged_types = merged.timings.iter().find(|r| r.name == "types");
        assert!(merged_types.is_some_and(|r| {
            r.status == "ok" && (r.seconds - 0.5).abs() < 1e-6 && r.source == "timing.jsonl"
        }));

        let _ = fs::remove_dir_all(&dir);
    }
}
