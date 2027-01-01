#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::glob_matches;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) fn toml_string_list(val: Option<&TomlValue>) -> Vec<String> {
    match val {
        Some(TomlValue::Str(s)) if !s.trim().is_empty() => vec![s.trim().to_owned()],
        Some(TomlValue::Array(items)) => items
            .iter()
            .filter_map(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn parse_universe_table(
    table: Option<&TomlValue>,
    source: &str,
    groups: &mut Vec<(String, Vec<String>)>,
    exclusions: &mut Vec<(String, String, String)>,
    errors: &mut Vec<String>,
) {
    let Some(tbl) = table.and_then(TomlValue::as_table) else {
        return;
    };
    let direct = toml_string_list(tbl.get("paths"));
    if !direct.is_empty() {
        groups.push((format!("{source}:universe"), direct));
    }
    if let Some(sub) = tbl.get("group").and_then(TomlValue::as_array) {
        for (idx, entry) in sub.iter().enumerate() {
            if let Some(etbl) = entry.as_table() {
                let name = etbl
                    .get("name")
                    .and_then(TomlValue::as_str)
                    .map_or_else(|| format!("group-{}", idx + 1), str::to_owned);
                let pats = toml_string_list(etbl.get("paths"));
                if !pats.is_empty() {
                    groups.push((format!("{source}:universe.{name}"), pats));
                }
            }
        }
    }
    for key in ["excluded", "exclude_paths"] {
        if let Some(raw) = tbl.get(key) {
            let src = format!("{source}.{key}");
            let Some(items) = raw.as_array() else {
                errors.push(format!("{src}: exclusions must be a list of tables"));
                continue;
            };
            for item in items {
                let pat = item
                    .get("path")
                    .or_else(|| item.get("pattern"))
                    .and_then(TomlValue::as_str)
                    .map_or("", str::trim);
                let reason = item
                    .get("reason")
                    .and_then(TomlValue::as_str)
                    .map_or("", str::trim);
                if pat.is_empty() || BROAD_EXCLUSION_PATTERNS.contains(&pat) {
                    errors.push(format!(
                        "{src}: invalid or overly broad exclusion pattern '{pat}'"
                    ));
                } else if reason.is_empty() {
                    errors.push(format!(
                        "{src}: exclusion '{pat}' requires a non-empty reason"
                    ));
                } else {
                    exclusions.push((pat.to_owned(), reason.to_owned(), src.clone()));
                }
            }
        }
    }
}

#[must_use]
pub fn audit_universe(root: &Path) -> UniverseReport {
    let Some(tracked) = git_tracked_files(root) else {
        return UniverseReport {
            exit_code: 2,
            ok: false,
            product_files: 0,
            accounted: Vec::new(),
            excluded: Vec::new(),
            unaccounted: Vec::new(),
            errors: Vec::new(),
            fatal_error: Some(String::from("not a git repository")),
        };
    };
    let (mut groups, mut exclusions, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    if let Ok(t) = fs::read_to_string(root.join("guards/manifest.toml")) {
        match parse_toml(&t) {
            Ok(doc) => parse_universe_table(
                doc.get("universe"),
                "guards/manifest.toml",
                &mut groups,
                &mut exclusions,
                &mut errors,
            ),
            Err(e) => errors.push(format!("manifest.toml: {e}")),
        }
    }
    if let Ok(t) = fs::read_to_string(root.join(THRESHOLDS_REL)) {
        match parse_toml(&t) {
            Ok(doc) => {
                for g in load_coverage_groups(&doc) {
                    if !g.paths.is_empty() {
                        groups.push((format!("thresholds:{}", g.key), g.paths));
                    }
                }
            }
            Err(e) => errors.push(format!("thresholds.toml: {e}")),
        }
    }
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).ok();
    if let Some(ref b) = binding_text {
        for row in markdown_table_rows(&markdown_section(b, "## Architecture")) {
            if row.len() >= 2 && !row[0].eq_ignore_ascii_case("part") && !row[0].starts_with('<') {
                let globs = extract_backticked(&row[1]);
                if !globs.is_empty() {
                    groups.push((format!("binding:{}", row[0].trim_matches('`')), globs));
                }
            }
        }
    }
    if let Ok(t) = fs::read_to_string(root.join("ratchet.toml")) {
        match parse_toml(&t) {
            Ok(doc) => {
                if let Some(parts) = doc
                    .get("architecture")
                    .and_then(TomlValue::as_table)
                    .and_then(|a| a.get("part"))
                    .and_then(TomlValue::as_array)
                {
                    for (idx, part) in parts.iter().enumerate() {
                        let name = part
                            .get("name")
                            .and_then(TomlValue::as_str)
                            .map_or_else(|| format!("part-{}", idx + 1), str::to_owned);
                        let pats = toml_string_list(part.get("paths").or_else(|| part.get("path")));
                        if !pats.is_empty() {
                            groups.push((format!("ratchet.toml:architecture.{name}"), pats));
                        }
                    }
                }
                if let Some(cov) = doc.get("coverage").and_then(TomlValue::as_table) {
                    for (name, entry) in cov {
                        let pats = toml_string_list(entry.get("paths"));
                        if !pats.is_empty() {
                            groups.push((format!("ratchet.toml:coverage.{name}"), pats));
                        }
                    }
                }
                parse_universe_table(
                    doc.get("universe"),
                    "ratchet.toml",
                    &mut groups,
                    &mut exclusions,
                    &mut errors,
                );
            }
            Err(e) => errors.push(format!("ratchet.toml: {e}")),
        }
    }
    let mut test_pats: Vec<String> = DEFAULT_TEST_PATTERNS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if let Some(ref b) = binding_text {
        let bullets = markdown_bullets(&markdown_section(b, "## Test paths"));
        for k in ["Tests", "Generated"] {
            if let Some(v) = bullets.get(k)
                && !v.starts_with("none:")
            {
                test_pats.extend(extract_backticked(v));
            }
        }
    }
    let product_files: Vec<String> = tracked
        .into_iter()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            SOURCE_SUFFIXES.iter().any(|s| low.ends_with(s))
                && !matches_any_glob_str(p, NON_PRODUCT_PATTERNS)
                && !matches_any_glob(p, &test_pats)
        })
        .collect();
    let (mut accounted, mut excluded, mut unaccounted) = (Vec::new(), Vec::new(), Vec::new());
    for path in &product_files {
        if let Some((gname, _)) = groups.iter().find(|(_, pats)| matches_any_glob(path, pats)) {
            accounted.push((path.clone(), gname.clone()));
        } else if let Some((_, reason, src)) = exclusions
            .iter()
            .find(|(pat, _, _)| glob_matches(pat, path))
        {
            excluded.push((path.clone(), reason.clone(), src.clone()));
        } else {
            unaccounted.push(path.clone());
        }
    }
    let ok = errors.is_empty() && unaccounted.is_empty();
    UniverseReport {
        exit_code: u8::from(!ok),
        ok,
        product_files: product_files.len(),
        accounted,
        excluded,
        unaccounted,
        errors,
        fatal_error: None,
    }
}

#[derive(Debug, Clone)]
pub(super) enum YamlVal {
    Str(String),
    Num(f64),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
}

impl YamlVal {
    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(super) fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }

    pub(super) fn as_map(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Map(m) => Some(m),
            _ => None,
        }
    }

    pub(super) fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

pub(super) fn parse_yaml_scalar(raw: &str) -> YamlVal {
    let v = raw.trim();
    if v.starts_with('[') && v.ends_with(']') {
        let items = v[1..v.len() - 1]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_yaml_scalar)
            .collect();
        return YamlVal::List(items);
    }
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        return YamlVal::Str(v[1..v.len() - 1].to_owned());
    }
    if let Ok(n) = v.parse::<f64>()
        && n.is_finite()
    {
        return YamlVal::Num(n);
    }
    YamlVal::Str(v.to_owned())
}

pub(super) fn parse_yaml_mapping(lines: &[(usize, String)]) -> BTreeMap<String, YamlVal> {
    let mut map: BTreeMap<String, YamlVal> = BTreeMap::new();
    let mut active_list: Option<(String, usize, Vec<YamlVal>)> = None;
    for (indent, text) in lines {
        if let Some((_, li, ref mut items)) = active_list
            && *indent > li
            && let Some(item) = text.strip_prefix("- ")
        {
            items.push(parse_yaml_scalar(item));
            continue;
        }
        if let Some((k, _, items)) = active_list.take() {
            map.insert(k, YamlVal::List(items));
        }
        if let Some((k, v)) = text.split_once(':') {
            let key = k.trim().to_owned();
            if v.trim().is_empty() {
                active_list = Some((key, *indent, Vec::new()));
            } else {
                map.insert(key, parse_yaml_scalar(v));
            }
        }
    }
    if let Some((k, _, items)) = active_list {
        map.insert(k, YamlVal::List(items));
    }
    map
}

pub(super) fn parse_adr_frontmatter(text: &str) -> BTreeMap<String, YamlVal> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return BTreeMap::new();
    }
    let Some(end_idx) = lines.iter().skip(1).position(|l| l.trim() == "---") else {
        return BTreeMap::new();
    };
    let mut result = BTreeMap::new();
    let mut section: Option<String> = None;
    let mut sec_lines: Vec<(usize, String)> = Vec::new();
    let flush = |res: &mut BTreeMap<String, YamlVal>, name: String, sl: &[(usize, String)]| {
        if sl
            .first()
            .is_some_and(|(_, t)| t == "-" || t.starts_with("- "))
        {
            let base = sl[0].0;
            let mut groups: Vec<Vec<(usize, String)>> = Vec::new();
            for (ind, txt) in sl {
                if *ind == base && (txt == "-" || txt.starts_with("- ")) {
                    let rest = txt.strip_prefix('-').unwrap_or("").trim();
                    groups.push(if rest.is_empty() {
                        Vec::new()
                    } else {
                        vec![(*ind + 2, rest.to_owned())]
                    });
                } else {
                    let _ = groups.last_mut().map(|last| last.push((*ind, txt.clone())));
                }
            }
            res.insert(
                name,
                YamlVal::List(
                    groups
                        .into_iter()
                        .filter(|g| !g.is_empty())
                        .map(|g| YamlVal::Map(parse_yaml_mapping(&g)))
                        .collect(),
                ),
            );
        } else {
            res.insert(name, YamlVal::Map(parse_yaml_mapping(sl)));
        }
    };
    for &line in &lines[1..=end_idx] {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            if let Some(sec) = section.take() {
                flush(&mut result, sec, &sec_lines);
                sec_lines.clear();
            }
            if let Some((k, v)) = t.split_once(':') {
                if v.trim().is_empty() {
                    section = Some(k.trim().to_owned());
                } else {
                    result.insert(k.trim().to_owned(), parse_yaml_scalar(v));
                }
            }
        } else if section.is_some() {
            sec_lines.push((indent, t.to_owned()));
        }
    }
    if let Some(sec) = section {
        flush(&mut result, sec, &sec_lines);
    }
    result
}

#[derive(Debug, Clone)]
pub struct TripwireEvaluation {
    pub adr_path: String,
    pub kind: String,
    pub status: String,
    pub detail: String,
    pub metric: String,
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    pub op: String,
    pub message: String,
}

impl TripwireEvaluation {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("adr_path"),
                JsonValue::Str(self.adr_path.clone()),
            ),
            (String::from("kind"), JsonValue::Str(self.kind.clone())),
            (String::from("status"), JsonValue::Str(self.status.clone())),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
            (String::from("metric"), JsonValue::Str(self.metric.clone())),
            (
                String::from("value"),
                self.value.map_or(JsonValue::Null, json_f64),
            ),
            (
                String::from("threshold"),
                self.threshold.map_or(JsonValue::Null, json_f64),
            ),
            (String::from("op"), JsonValue::Str(self.op.clone())),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct LoopBreakerPrompt {
    pub gate: String,
    pub consecutive_failures: usize,
    pub required_hypotheses: usize,
    pub message: String,
}

impl LoopBreakerPrompt {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("gate"), JsonValue::Str(self.gate.clone())),
            (
                String::from("consecutive_failures"),
                JsonValue::U64(self.consecutive_failures as u64),
            ),
            (
                String::from("required_hypotheses"),
                JsonValue::U64(self.required_hypotheses as u64),
            ),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
        ])
    }
}

pub(super) fn read_jsonl_records(path: &Path) -> Vec<JsonValue> {
    fs::read_to_string(path)
        .map(|t| {
            t.lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| parse_json(l).ok())
                .filter(|v| v.as_object().is_some())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn record_matches_gate(rec: &JsonValue, gate: Option<&str>) -> bool {
    gate.is_none_or(|g| {
        rec.get("key").and_then(JsonValue::as_str) == Some(g)
            || rec.get("gate").and_then(JsonValue::as_str) == Some(g)
    })
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(super) fn compute_telemetry_metric(
    records: &[JsonValue],
    metric: &str,
    gate: Option<&str>,
    window: Option<usize>,
) -> Option<f64> {
    let trim_win = |mut v: Vec<f64>| -> Vec<f64> {
        if let Some(w) = window
            && v.len() > w
        {
            v = v.split_off(v.len() - w);
        }
        v
    };
    if metric == "gate_duration_seconds" || metric == "gate_p95_seconds" {
        let mut vals = trim_win(
            records
                .iter()
                .filter(|r| r.get("kind").is_none() && record_matches_gate(r, gate))
                .filter_map(|r| r.get("seconds").and_then(JsonValue::as_f64))
                .collect(),
        );
        if vals.is_empty() {
            return None;
        }
        if metric == "gate_duration_seconds" {
            return vals.last().copied();
        }
        vals.sort_by(f64::total_cmp);
        let idx = ((0.95 * vals.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(vals.len() - 1);
        return Some(vals[idx]);
    }
    if metric == "flake_rate" {
        let mut outcomes: BTreeMap<(String, String), BTreeSet<bool>> = BTreeMap::new();
        for r in records
            .iter()
            .filter(|r| r.get("kind").is_none() && record_matches_gate(r, gate))
        {
            if let (Some(k), Some(t), Some(c)) = (
                r.get("key").and_then(JsonValue::as_str),
                r.get("tree")
                    .and_then(JsonValue::as_str)
                    .filter(|s| *s != "none"),
                r.get("exit").and_then(JsonValue::as_i64),
            ) {
                outcomes
                    .entry((k.to_owned(), t.to_owned()))
                    .or_default()
                    .insert(c == 0);
            }
        }
        return (!outcomes.is_empty()).then(|| {
            outcomes.values().filter(|s| s.len() > 1).count() as f64 / outcomes.len() as f64
        });
    }
    if metric == "guard_denial_rate" {
        let decisions: Vec<String> = records
            .iter()
            .filter(|r| record_matches_gate(r, gate))
            .filter_map(|r| r.get("decision").and_then(JsonValue::as_str))
            .map(str::to_ascii_lowercase)
            .collect();
        if !decisions.is_empty() {
            let denied = decisions
                .iter()
                .filter(|d| *d == "deny" || *d == "denied")
                .count();
            return Some(denied as f64 / decisions.len() as f64);
        }
    }
    let vals = trim_win(
        records
            .iter()
            .filter(|r| record_matches_gate(r, gate))
            .filter_map(|r| {
                let raw = if r.get("metric").and_then(JsonValue::as_str) == Some(metric) {
                    r.get("value")
                } else {
                    r.get(metric)
                };
                raw.and_then(JsonValue::as_f64)
            })
            .collect(),
    );
    vals.last().copied()
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn eval_tripwire_entry(
    adr_path: &str,
    raw: &YamlVal,
    records: &[JsonValue],
    root: &Path,
    run_commands: bool,
) -> TripwireEvaluation {
    let mk = |kind: &str, status: &str, detail: String| TripwireEvaluation {
        adr_path: adr_path.to_owned(),
        kind: kind.to_owned(),
        status: status.to_owned(),
        detail,
        metric: String::new(),
        value: None,
        threshold: None,
        op: String::new(),
        message: String::new(),
    };
    let Some(map) = raw.as_map() else {
        return mk(
            "unknown",
            "error",
            String::from("tripwire entry must be a mapping"),
        );
    };
    let kind = map
        .get("kind")
        .and_then(YamlVal::as_str)
        .unwrap_or("unknown");
    let message = map
        .get("message")
        .and_then(YamlVal::as_str)
        .unwrap_or("")
        .to_owned();
    if kind == "telemetry" {
        let (Some(metric), Some(op), Some(threshold)) = (
            map.get("metric")
                .and_then(YamlVal::as_str)
                .filter(|s| !s.is_empty()),
            map.get("op")
                .and_then(YamlVal::as_str)
                .filter(|s| matches!(*s, ">" | ">=" | "<" | "<=")),
            map.get("threshold").and_then(YamlVal::as_f64),
        ) else {
            return mk(
                "telemetry",
                "error",
                String::from("invalid telemetry tripwire fields"),
            );
        };
        let gate = map
            .get("gate")
            .and_then(YamlVal::as_str)
            .filter(|s| !s.is_empty());
        let window = map
            .get("window_runs")
            .and_then(YamlVal::as_f64)
            .filter(|&v| v > 0.0)
            .map(|v| v as usize);
        let label = gate.map_or_else(|| metric.to_owned(), |g| format!("{metric}[{g}]"));
        let Some(value) = compute_telemetry_metric(records, metric, gate, window) else {
            return TripwireEvaluation {
                metric: metric.to_owned(),
                threshold: Some(threshold),
                op: op.to_owned(),
                message,
                ..mk(
                    "telemetry",
                    "no_data",
                    format!("{label}: no telemetry data yet"),
                )
            };
        };
        let tripped = match op {
            ">" => value > threshold,
            ">=" => value >= threshold,
            "<" => value < threshold,
            _ => value <= threshold,
        };
        let status = if tripped { "tripped" } else { "ok" };
        let detail = format!("{label}={value} ({op} {threshold})");
        return TripwireEvaluation {
            metric: metric.to_owned(),
            value: Some(value),
            threshold: Some(threshold),
            op: op.to_owned(),
            message,
            ..mk("telemetry", status, detail)
        };
    }
    if kind == "command" {
        let argv: Vec<String> = map
            .get("command")
            .and_then(YamlVal::as_list)
            .map(|l| {
                l.iter()
                    .filter_map(YamlVal::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if argv.is_empty() {
            return mk(
                "command",
                "error",
                String::from("`command` must be a non-empty list of strings"),
            );
        }
        let expected = map
            .get("expect_exit")
            .and_then(YamlVal::as_f64)
            .map_or(0, |v| v as i32);
        let timeout = map
            .get("timeout")
            .and_then(YamlVal::as_f64)
            .filter(|&v| v > 0.0)
            .unwrap_or(30.0);
        let cmd_text = argv.join(" ");
        if !run_commands {
            return TripwireEvaluation {
                message,
                ..mk(
                    "command",
                    "skipped",
                    format!("command `{cmd_text}` skipped"),
                )
            };
        }
        return match run_process_with_timeout(
            &argv,
            root,
            None,
            Duration::from_secs_f64(timeout),
            &[],
        ) {
            Ok(out) if !out.timed_out && out.exit_code == Some(expected) => mk(
                "command",
                "ok",
                format!("command `{cmd_text}` exited {expected}"),
            ),
            Ok(out) => mk(
                "command",
                "tripped",
                format!(
                    "command `{cmd_text}` exited {:?} (expected {expected})",
                    out.exit_code
                ),
            ),
            Err(e) => mk(
                "command",
                "error",
                format!("command `{cmd_text}` could not run: {e}"),
            ),
        };
    }
    mk(kind, "error", format!("unsupported kind `{kind}`"))
}

#[must_use]
pub fn evaluate_adr_tripwires(root: &Path, run_commands: bool) -> Vec<TripwireEvaluation> {
    let adr_dir = root.join("docs/adr");
    if !adr_dir.is_dir() {
        return Vec::new();
    }
    let mut records = read_jsonl_records(&root.join(TIMING_LOG_REL));
    records.extend(read_jsonl_records(&root.join(TELEMETRY_LOG_REL)));
    let mut paths: Vec<PathBuf> = fs::read_dir(&adr_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    paths.sort();
    let mut results = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let meta = parse_adr_frontmatter(&text);
        let status = meta
            .get("status")
            .and_then(YamlVal::as_str)
            .unwrap_or("accepted")
            .trim()
            .to_ascii_lowercase();
        if INACTIVE_ADR_STATUSES.iter().any(|s| status.starts_with(s)) {
            continue;
        }
        let rel = path_to_posix(path.strip_prefix(root).unwrap_or(&path));
        if let Some(single) = meta.get("tripwire") {
            results.push(eval_tripwire_entry(
                &rel,
                single,
                &records,
                root,
                run_commands,
            ));
        }
        if let Some(many) = meta.get("tripwires").and_then(YamlVal::as_list) {
            for item in many {
                results.push(eval_tripwire_entry(
                    &rel,
                    item,
                    &records,
                    root,
                    run_commands,
                ));
            }
        }
    }
    results
}

#[must_use]
pub fn render_tripwire_evaluations_text(evaluations: &[TripwireEvaluation]) -> String {
    let count = |s: &str| evaluations.iter().filter(|e| e.status == s).count();
    let (tripped, errors) = (count("tripped"), count("error"));
    let verdict = if tripped > 0 || errors > 0 {
        "red"
    } else {
        "green"
    };
    let mut out = format!(
        "adr-tripwires: {verdict} ({tripped} tripped, {errors} error(s), {} ok, {} skipped, {} no-data)\n",
        count("ok"),
        count("skipped"),
        count("no_data")
    );
    for e in evaluations {
        let tag = if e.status == "tripped" {
            "refuted"
        } else {
            e.status.as_str()
        };
        let _ = writeln!(out, "  - [{tag}] {}: {}", e.adr_path, e.detail);
    }
    out
}

#[must_use]
pub fn check_loop_breaker(root: &Path, gate_filter: Option<&str>) -> Vec<LoopBreakerPrompt> {
    let mut streaks: BTreeMap<String, usize> = BTreeMap::new();
    for rec in read_jsonl_records(&root.join(TIMING_LOG_REL)) {
        if rec.get("kind").is_some() {
            continue;
        }
        if let (Some(key), Some(code)) = (
            rec.get("key")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty()),
            rec.get("exit").and_then(JsonValue::as_i64),
        ) && gate_filter.is_none_or(|f| f == key)
        {
            let e = streaks.entry(key.to_owned()).or_insert(0);
            *e = if code == 0 { 0 } else { *e + 1 };
        }
    }
    streaks
        .into_iter()
        .filter(|(_, c)| *c >= 2)
        .map(|(gate, count)| LoopBreakerPrompt {
            message: format!(
                "gate `{gate}` failed {count} times in a row: write at least 2 competing hypotheses and run one discriminating check before attempting another patch"
            ),
            gate,
            consecutive_failures: count,
            required_hypotheses: 2,
        })
        .collect()
}

#[must_use]
pub fn render_loop_breaker_text(prompts: &[LoopBreakerPrompt]) -> String {
    if prompts.is_empty() {
        return String::from("loop-breaker: green (no gate failed twice in a row)\n");
    }
    let mut out = format!(
        "loop-breaker: stop ({} gate(s) failed repeatedly)\n",
        prompts.len()
    );
    for p in prompts {
        let _ = writeln!(out, "  - {}", p.message);
    }
    out
}

#[derive(Debug, Clone)]
pub struct LoadTarget {
    pub method: String,
    pub url: String,
    pub expected_status: Option<u16>,
    pub body: Option<Vec<u8>>,
}

impl LoadTarget {
    #[must_use]
    pub fn label(&self) -> String {
        format!("{} {}", self.method, self.url)
    }

    #[must_use]
    pub fn announcement_line(&self) -> String {
        let mut line = format!("{} {}", self.method, self.url);
        if let Some(status) = self.expected_status {
            let _ = write!(line, " {status}");
            if let Some(body) = &self.body {
                let _ = write!(line, " {}", String::from_utf8_lossy(body));
            }
        }
        line
    }

    #[must_use]
    pub const fn accepts(&self, status: u16) -> bool {
        match self.expected_status {
            Some(exp) => status == exp,
            None => status < 400,
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_load_target(spec: &str) -> Result<LoadTarget, String> {
    let trimmed = spec.trim();
    let first = trimmed.split_whitespace().next().unwrap_or("");
    let (method, rest) = if HTTP_METHODS.contains(&first) {
        (first.to_owned(), trimmed[first.len()..].trim_start())
    } else {
        (String::from("GET"), trimmed)
    };
    let url = rest.split_whitespace().next().unwrap_or("");
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("'{url}' is not an http or https URL"));
    }
    let tail = rest[url.len()..].trim_start();
    let (expected_status, body) = if tail.is_empty() {
        (None, None)
    } else {
        let tok = tail.split_whitespace().next().unwrap_or("");
        let code = (tok.len() == 3)
            .then(|| tok.parse::<u16>().ok())
            .flatten()
            .ok_or_else(|| format!("'{spec}' is not [METHOD] URL [STATUS [BODY]]"))?;
        let b = tail[tok.len()..].trim_start();
        (Some(code), (!b.is_empty()).then(|| b.as_bytes().to_vec()))
    };
    Ok(LoadTarget {
        method,
        url: url.to_owned(),
        expected_status,
        body,
    })
}

pub(super) enum ProbeError {
    Refused(String),
    ConnectionLost(String),
    Other(String),
}

impl ProbeError {
    fn message(self) -> String {
        match self {
            Self::Refused(m) | Self::ConnectionLost(m) | Self::Other(m) => m,
        }
    }
}

pub(super) fn classify_io_error(phase: &str, err: &std::io::Error) -> ProbeError {
    let msg = format!("{phase} error: {err}");
    if err.kind() == std::io::ErrorKind::ConnectionRefused {
        ProbeError::Refused(msg)
    } else if matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionAborted
    ) {
        ProbeError::ConnectionLost(msg)
    } else {
        ProbeError::Other(msg)
    }
}

pub(super) fn send_http_probe(
    target: &LoadTarget,
    timeout: Duration,
) -> Result<(f64, u16), ProbeError> {
    let rest = target
        .url
        .strip_prefix("http://")
        .ok_or_else(|| ProbeError::Other(format!("unsupported scheme in '{}'", target.url)))?;
    let (auth, path) = rest
        .find('/')
        .map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    let (host, port) = auth
        .rsplit_once(':')
        .and_then(|(h, p)| Some((h, p.parse::<u16>().ok()?)))
        .unwrap_or((auth, 80));
    let addr = format!("{host}:{port}")
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .ok_or_else(|| ProbeError::Other(format!("unable to resolve {host}:{port}")))?;
    let started = Instant::now();
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| classify_io_error("connect", &e))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let body = target.body.as_deref().unwrap_or(&[]);
    let mut req = format!(
        "{} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n",
        target.method
    );
    if !body.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        let _ = write!(req, "Content-Length: {}\r\n", body.len());
    }
    req.push_str("\r\n");
    let mut raw_req = req.into_bytes();
    raw_req.extend_from_slice(body);
    let _ = stream.write_all(&raw_req);
    let mut response = Vec::new();
    let read_res = stream.read_to_end(&mut response);
    if response.is_empty() {
        if let Err(e) = read_res {
            return Err(classify_io_error("read", &e));
        }
        return Err(ProbeError::ConnectionLost(String::from(
            "connection closed before response",
        )));
    }
    let elapsed = started.elapsed().as_secs_f64();
    let first_line = String::from_utf8_lossy(&response)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ProbeError::Other(format!("malformed HTTP response: '{first_line}'")))?;
    Ok((elapsed, status))
}

#[must_use]
pub fn same_url_place(a: &str, b: &str) -> bool {
    let split = |u: &str| -> (String, String, String) {
        let rest = u
            .strip_prefix("http://")
            .or_else(|| u.strip_prefix("https://"))
            .unwrap_or(u);
        let (netloc, after_host) = rest
            .find(['/', '?'])
            .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
        let (path_raw, query) = after_host
            .split_once('?')
            .map_or((after_host, ""), |(p, q)| (p, q));
        let path = if path_raw.is_empty() { "/" } else { path_raw };
        (netloc.to_owned(), path.to_owned(), query.to_owned())
    };
    split(a) == split(b)
}

/// Resolve load-smoke targets enforcing the readiness-only guard unless `--health-only` is set.
///
/// # Errors
/// Returns `(is_usage, message)` when no target can be resolved or when every target is the
/// readiness URL without `--health-only`.
pub fn resolve_load_smoke_targets(
    urls: Vec<LoadTarget>,
    ready: Option<&LoadTarget>,
    health_only: bool,
) -> Result<(Vec<LoadTarget>, Option<String>), (bool, String)> {
    let targets = if !urls.is_empty() {
        urls
    } else if health_only {
        if let Some(r) = ready {
            vec![r.clone()]
        } else {
            return Err((
                true,
                String::from(
                    "ratchet quality load-smoke: --health-only requires --ready or RATCHET_READY",
                ),
            ));
        }
    } else {
        return Err((
            true,
            String::from(
                "ratchet quality load-smoke: name a --url per route, or --health-only while readiness is the only route",
            ),
        ));
    };
    if let Some(ready_target) = ready
        && targets
            .iter()
            .all(|t| same_url_place(&t.url, &ready_target.url))
    {
        if health_only {
            return Ok((
                targets,
                Some(String::from(
                    "load-smoke: health only: readiness is the one route requested (--health-only); name the first real route here when it lands",
                )),
            ));
        }
        return Err((
            false,
            format!(
                "every --url is the readiness URL {}: the smoke overlaps no request a user makes; add a --url per route worth overlapping, or pass --health-only while readiness is the service's only route",
                ready_target.url
            ),
        ));
    }
    Ok((targets, None))
}

#[derive(Debug, Clone, PartialEq)]
pub struct UntilStoppedConfig {
    pub stopping: PathBuf,
    pub sending: PathBuf,
    pub hold_within_secs: f64,
}

#[must_use]
pub fn holding_marker_path(sending: &Path) -> PathBuf {
    let mut os = sending.as_os_str().to_os_string();
    os.push(".holding");
    PathBuf::from(os)
}

pub(super) fn announce_and_wait_hold(
    cfg: &UntilStoppedConfig,
    targets: &[LoadTarget],
) -> Result<(), String> {
    let body = targets
        .iter()
        .map(LoadTarget::announcement_line)
        .collect::<Vec<_>>()
        .join("\n");
    let mut pending = cfg.sending.as_os_str().to_os_string();
    pending.push(".pending");
    let pending_path = PathBuf::from(pending);
    fs::write(&pending_path, format!("{body}\n"))
        .and_then(|()| fs::rename(&pending_path, &cfg.sending))
        .map_err(|e| format!("cannot announce sending targets: {e}"))?;
    let holding = holding_marker_path(&cfg.sending);
    let deadline = Instant::now() + Duration::from_secs_f64(cfg.hold_within_secs.max(0.01));
    while !holding.exists() && !cfg.stopping.exists() {
        if Instant::now() >= deadline {
            return Err(format!(
                "the gate did not release load-smoke within {}s",
                cfg.hold_within_secs
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LoadSmokeOptions {
    pub targets: Vec<LoadTarget>,
    pub concurrency: usize,
    pub requests: Option<usize>,
    pub seconds: f64,
    pub min_requests: usize,
    pub timeout_secs: f64,
    pub until_stopped: Option<UntilStoppedConfig>,
}

#[derive(Debug, Clone)]
pub struct LoadSmokeReport {
    pub ok: bool,
    pub answered: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub problems: Vec<String>,
}

impl LoadSmokeReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        if self.answered > 0 {
            let _ = writeln!(
                out,
                "load-smoke: {} answered; latency ms p50 {:.0} p95 {:.0} p99 {:.0} max {:.0} (printed, not judged)",
                self.answered, self.p50_ms, self.p95_ms, self.p99_ms, self.max_ms
            );
        }
        if self.problems.is_empty() {
            let _ = writeln!(out, "load-smoke: green");
        } else {
            for p in &self.problems {
                let _ = writeln!(out, "load-smoke: red: {p}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("answered"),
                JsonValue::U64(self.answered as u64),
            ),
            (
                String::from("p50_ms"),
                json_f64(round_one_decimal(self.p50_ms)),
            ),
            (
                String::from("p95_ms"),
                json_f64(round_one_decimal(self.p95_ms)),
            ),
            (
                String::from("p99_ms"),
                json_f64(round_one_decimal(self.p99_ms)),
            ),
            (
                String::from("max_ms"),
                json_f64(round_one_decimal(self.max_ms)),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(super) fn latency_percentile(sorted: &[f64], frac: f64) -> f64 {
    if sorted.is_empty() {
        0.0
    } else {
        sorted[((frac * sorted.len() as f64) as usize).min(sorted.len() - 1)] * 1000.0
    }
}

pub(super) fn run_load_worker(
    wid: usize,
    targets: &[LoadTarget],
    max_reqs: Option<usize>,
    issued: &AtomicUsize,
    stopping: Option<&Path>,
    timeout: Duration,
    deadline: Instant,
) -> (Vec<f64>, BTreeMap<String, usize>) {
    let (mut lats, mut errs, mut turn) = (Vec::new(), BTreeMap::new(), wid);
    loop {
        if let Some(lim) = max_reqs {
            let prev = issued.fetch_add(1, Ordering::Relaxed);
            if prev >= lim {
                break;
            }
            turn = prev;
        }
        let after_stop = stopping.is_some_and(Path::exists);
        let goal = &targets[turn % targets.len()];
        match send_http_probe(goal, timeout) {
            Ok((secs, status)) => {
                lats.push(secs);
                if !goal.accepts(status) {
                    *errs
                        .entry(format!("{}: HTTP {status}", goal.label()))
                        .or_insert(0) += 1;
                }
            }
            Err(e) => {
                let stopped = stopping.is_some_and(Path::exists);
                if stopped {
                    match e {
                        ProbeError::Refused(_) => break,
                        ProbeError::ConnectionLost(_) if after_stop => break,
                        other => {
                            *errs
                                .entry(format!("{}: {}", goal.label(), other.message()))
                                .or_insert(0) += 1;
                            break;
                        }
                    }
                }
                *errs
                    .entry(format!("{}: {}", goal.label(), e.message()))
                    .or_insert(0) += 1;
            }
        }
        turn += 1;
        if stopping.is_some_and(Path::exists) {
            break;
        }
        if max_reqs.is_none() && Instant::now() >= deadline {
            break;
        }
    }
    (lats, errs)
}

#[must_use]
pub fn run_load_smoke(options: &LoadSmokeOptions) -> LoadSmokeReport {
    if let Some(cfg) = &options.until_stopped
        && let Err(problem) = announce_and_wait_hold(cfg, &options.targets)
    {
        return LoadSmokeReport {
            ok: false,
            answered: 0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
            problems: vec![problem],
        };
    }
    let targets = Arc::new(options.targets.clone());
    let latencies_acc: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let errors_acc: Arc<Mutex<BTreeMap<String, usize>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let issued = Arc::new(AtomicUsize::new(0));
    let stopping_path = options.until_stopped.as_ref().map(|c| c.stopping.clone());
    let timeout = Duration::from_secs_f64(options.timeout_secs.max(0.05));
    let deadline = Instant::now() + Duration::from_secs_f64(options.seconds.max(0.01));
    let max_reqs = options.requests;
    let handles: Vec<_> = (0..options.concurrency.max(1))
        .map(|wid| {
            let (targets_arc, lats_arc, errs_arc, issued_arc, stopping_arc) = (
                Arc::clone(&targets),
                Arc::clone(&latencies_acc),
                Arc::clone(&errors_acc),
                Arc::clone(&issued),
                stopping_path.clone(),
            );
            thread::spawn(move || {
                let (lats, errs) = run_load_worker(
                    wid,
                    &targets_arc,
                    max_reqs,
                    &issued_arc,
                    stopping_arc.as_deref(),
                    timeout,
                    deadline,
                );
                lats_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(lats);
                let mut g = errs_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (k, v) in errs {
                    *g.entry(k).or_insert(0) += v;
                }
            })
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
    let mut latencies = latencies_acc.lock().map(|g| g.clone()).unwrap_or_default();
    latencies.sort_by(f64::total_cmp);
    let errors = errors_acc.lock().map(|g| g.clone()).unwrap_or_default();
    let mut problems: Vec<String> = errors
        .into_iter()
        .take(5)
        .map(|(w, c)| format!("{c} x {w}"))
        .collect();
    if latencies.len() < options.min_requests {
        problems.push(format!(
            "{} requests answered, under the floor of {}",
            latencies.len(),
            options.min_requests
        ));
    }
    LoadSmokeReport {
        ok: problems.is_empty(),
        answered: latencies.len(),
        p50_ms: latency_percentile(&latencies, 0.5),
        p95_ms: latency_percentile(&latencies, 0.95),
        p99_ms: latency_percentile(&latencies, 0.99),
        max_ms: latency_percentile(&latencies, 1.0),
        problems,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParserFuzzMode {
    Parser,
    Lister,
}

#[derive(Debug, Clone)]
pub struct ParserFuzzOptions {
    pub mode: ParserFuzzMode,
    pub timeout_secs: f64,
    pub extension: String,
    pub command: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ParserFuzzReport {
    pub ok: bool,
    pub cases_run: usize,
    pub problems: Vec<String>,
}

impl ParserFuzzReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.problems.is_empty() {
            return format!("parser-fuzz: green ({} cases passed)\n", self.cases_run);
        }
        format!(
            "{}\n",
            self.problems
                .iter()
                .map(|p| format!("parser-fuzz: red: {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("cases_run"),
                JsonValue::U64(self.cases_run as u64),
            ),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

#[must_use]
pub fn parser_fuzz_corpus() -> Vec<(&'static str, Vec<u8>)> {
    let mut long_line = b"x = ".to_vec();
    long_line.extend(std::iter::repeat_n(b'a', 8192));
    long_line.push(b'\n');
    vec![
        ("empty", Vec::new()),
        ("utf8-bom", b"\xef\xbb\xbfalpha = 1\n".to_vec()),
        (
            "crlf-and-cr",
            b"alpha = 1\r\nbeta = 2\rgamma = 3\r\n".to_vec(),
        ),
        ("no-final-newline", b"alpha = 1".to_vec()),
        ("unclosed-quote", b"text = \"unterminated string\n".to_vec()),
        (
            "unclosed-comment",
            b"/* unterminated block comment\n".to_vec(),
        ),
        ("unclosed-bracket", b"items = ([{1, 2\n".to_vec()),
        (
            "escaped-quotes",
            b"a = \"escaped \\\" quote \\\\\" + 'single \\' \\\\'\n".to_vec(),
        ),
        (
            "nested-comments",
            b"/* outer /* inner */ still open? */\n".to_vec(),
        ),
        (
            "null-and-invalid-utf8",
            b"alpha\x00beta\xff\xfe\xfd\n".to_vec(),
        ),
        ("long-single-line", long_line),
        (
            "multibyte-unicode",
            "emoji = '\u{2697}' # caf\u{00e9} \u{2014} \u{03c0}\n"
                .as_bytes()
                .to_vec(),
        ),
    ]
}

#[must_use]
pub fn validate_lister_output(name: &str, data: &[u8], stdout: &[u8]) -> Vec<String> {
    let src = String::from_utf8_lossy(data);
    let src_lines: Vec<&str> = src.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let out = String::from_utf8_lossy(stdout);
    let mut problems = Vec::new();
    for row in out.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = row.splitn(4, '\t').collect();
        if fields.len() != 4 || fields[0].is_empty() || !matches!(fields[2], "comment" | "doc") {
            problems.push(format!("{name}: malformed lister record: {row:?}"));
            continue;
        }
        let Ok(line_no) = fields[1].parse::<usize>() else {
            problems.push(format!("{name}: malformed lister line: {row:?}"));
            continue;
        };
        if line_no == 0 || line_no > src_lines.len() {
            problems.push(format!("{name}: lister line {line_no} out of range"));
        } else if !src_lines[line_no - 1].contains(fields[3]) {
            problems.push(format!(
                "{name}: lister text {:?} not found on line {line_no}",
                fields[3]
            ));
        }
    }
    problems
}

#[must_use]
pub fn run_parser_fuzz(root: &Path, options: &ParserFuzzOptions) -> ParserFuzzReport {
    let corpus = parser_fuzz_corpus();
    let timeout = Duration::from_secs_f64(options.timeout_secs.max(0.05));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp_dir =
        std::env::temp_dir().join(format!("ratchet-fuzz-{}-{stamp}", std::process::id()));
    let _ = fs::create_dir_all(&temp_dir);
    let mut problems = Vec::new();
    for (name, data) in &corpus {
        let sample = temp_dir.join(format!("case_{name}{}", options.extension));
        let _ = fs::write(&sample, data);
        let target = sample.to_string_lossy();
        let argv: Vec<String> = if options.command.iter().any(|p| p.contains("{file}")) {
            options
                .command
                .iter()
                .map(|p| p.replace("{file}", target.as_ref()))
                .collect()
        } else {
            let mut v = options.command.clone();
            v.push(target.into_owned());
            v
        };
        let run = || match run_process_with_timeout(&argv, root, None, timeout, &[]) {
            Ok(o) if o.timed_out => Err(format!("{name}: timed out")),
            Ok(o) if o.exit_code.is_none() => Err(format!("{name}: crashed with signal")),
            Ok(o) => Ok(o),
            Err(e) => Err(format!("{name}: {e}")),
        };
        match run().and_then(|first| run().map(|second| (first, second))) {
            Ok((first, second)) => {
                if first.exit_code != second.exit_code || first.stdout != second.stdout {
                    problems.push(format!(
                        "{name}: non-deterministic result across repeated runs"
                    ));
                } else if options.mode == ParserFuzzMode::Lister && first.exit_code == Some(0) {
                    problems.extend(validate_lister_output(name, data, &first.stdout));
                }
            }
            Err(e) => problems.push(e),
        }
    }
    let _ = fs::remove_dir_all(&temp_dir);
    ParserFuzzReport {
        ok: problems.is_empty(),
        cases_run: corpus.len(),
        problems,
    }
}
