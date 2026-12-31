use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{JsonValue, parse_json};

pub const TELEMETRY_SCHEMA_VERSION: u32 = 1;
pub const EVENTS_FILENAME: &str = "events.jsonl";
pub const REPO_TELEMETRY_REL: &str = ".ratchet/telemetry.jsonl";
pub const PRUNE_CANDIDATE_SECONDS: f64 = 30.0;
pub const PRUNE_MIN_RUNS: u64 = 25;
pub const PRUNE_EXEMPT_GATES: [&str; 26] = [
    "secrets",
    "secrets-staged",
    "pins",
    "flags",
    "flags-expired",
    "ratchet-lowered",
    "lint-workflows",
    "guard-diff",
    "settings-check",
    "snapshots-check",
    "markers",
    "markers-staged",
    "suppressions",
    "suppressions-staged",
    "commits",
    "change-size",
    "incidents",
    "triggers",
    "conformance",
    "ssrf-refusal",
    "authz-check",
    "supply-chain",
    "error-envelopes",
    "wire-compat",
    "fail-closed",
    "log-redaction",
];
const SECONDS_PER_DAY: u64 = 86_400;
const SECONDS_PER_WEEK: f64 = 604_800.0;

#[must_use]
pub fn is_prune_exempt_gate(gate: &str) -> bool {
    PRUNE_EXEMPT_GATES.contains(&gate)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelemetryError {
    InvalidJson(String),
    InvalidSchema(String),
    Io(String),
}

impl fmt::Display for TelemetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(msg) => write!(f, "invalid telemetry JSON: {msg}"),
            Self::InvalidSchema(msg) => write!(f, "invalid telemetry event: {msg}"),
            Self::Io(msg) => write!(f, "telemetry I/O error: {msg}"),
        }
    }
}

impl std::error::Error for TelemetryError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardAction {
    Allow,
    Deny,
    Ask,
}

impl GuardAction {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" | "allowed" | "accepted" => Some(Self::Allow),
            "deny" | "denied" | "block" | "declined" => Some(Self::Deny),
            "ask" | "prompt" => Some(Self::Ask),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Ask => "ask",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMode {
    Agent,
    Owner,
    Wait,
}

impl MergeMode {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" | "agent-merge-ready" => Some(Self::Agent),
            "owner" | "owner-merge-ready" => Some(Self::Owner),
            "wait" => Some(Self::Wait),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Owner => "owner",
            Self::Wait => "wait",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TelemetryPayload {
    GateRun {
        repo: String,
        branch: String,
        gate: String,
        tier: String,
        status: String,
        duration_s: f64,
        cache_hit: Option<bool>,
        caught_defect: bool,
    },
    BiteRun {
        repo: String,
        gate: String,
        bite: String,
        passed: bool,
        duration_s: f64,
    },
    GuardDecision {
        repo: String,
        rule: String,
        action: GuardAction,
        latency_ms: u64,
    },
    MergeVerdict {
        repo: String,
        pr: String,
        merge_mode: MergeMode,
        cycle_time_s: f64,
    },
    FlakeEvent {
        repo: String,
        gate: String,
        test_name: String,
    },
    FormalRun {
        repo: String,
        model: String,
        backend: String,
        passed: bool,
        states_explored: u64,
        cached: bool,
        duration_s: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct TelemetryEvent {
    pub version: u32,
    pub ts: u64,
    pub payload: TelemetryPayload,
}

impl TelemetryEvent {
    #[must_use]
    pub fn repo(&self) -> &str {
        match &self.payload {
            TelemetryPayload::GateRun { repo, .. }
            | TelemetryPayload::BiteRun { repo, .. }
            | TelemetryPayload::GuardDecision { repo, .. }
            | TelemetryPayload::MergeVerdict { repo, .. }
            | TelemetryPayload::FlakeEvent { repo, .. }
            | TelemetryPayload::FormalRun { repo, .. } => repo.as_str(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match &self.payload {
            TelemetryPayload::GateRun { .. } => "gate_run",
            TelemetryPayload::BiteRun { .. } => "bite_run",
            TelemetryPayload::GuardDecision { .. } => "guard_decision",
            TelemetryPayload::MergeVerdict { .. } => "merge_verdict",
            TelemetryPayload::FlakeEvent { .. } => "flake_event",
            TelemetryPayload::FormalRun { .. } => "formal_run",
        }
    }

    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn to_json(&self) -> String {
        let mut fields = vec![
            (
                String::from("version"),
                JsonValue::U64(u64::from(self.version)),
            ),
            (String::from("ts"), JsonValue::U64(self.ts)),
            (
                String::from("kind"),
                JsonValue::Str(String::from(self.kind())),
            ),
        ];
        match &self.payload {
            TelemetryPayload::GateRun {
                repo,
                branch,
                gate,
                tier,
                status,
                duration_s,
                cache_hit,
                caught_defect,
            } => {
                fields.push((String::from("repo"), JsonValue::Str(repo.clone())));
                fields.push((String::from("branch"), JsonValue::Str(branch.clone())));
                fields.push((String::from("gate"), JsonValue::Str(gate.clone())));
                fields.push((String::from("tier"), JsonValue::Str(tier.clone())));
                fields.push((String::from("status"), JsonValue::Str(status.clone())));
                fields.push((String::from("duration_s"), float_json(*duration_s)));
                fields.push((
                    String::from("cache_hit"),
                    cache_hit.map_or(JsonValue::Null, JsonValue::Bool),
                ));
                fields.push((
                    String::from("caught_defect"),
                    JsonValue::Bool(*caught_defect),
                ));
            }
            TelemetryPayload::BiteRun {
                repo,
                gate,
                bite,
                passed,
                duration_s,
            } => {
                fields.push((String::from("repo"), JsonValue::Str(repo.clone())));
                fields.push((String::from("gate"), JsonValue::Str(gate.clone())));
                fields.push((String::from("bite"), JsonValue::Str(bite.clone())));
                fields.push((String::from("passed"), JsonValue::Bool(*passed)));
                fields.push((String::from("duration_s"), float_json(*duration_s)));
            }
            TelemetryPayload::GuardDecision {
                repo,
                rule,
                action,
                latency_ms,
            } => {
                fields.push((String::from("repo"), JsonValue::Str(repo.clone())));
                fields.push((String::from("rule"), JsonValue::Str(rule.clone())));
                fields.push((
                    String::from("action"),
                    JsonValue::Str(String::from(action.as_str())),
                ));
                fields.push((String::from("latency_ms"), JsonValue::U64(*latency_ms)));
            }
            TelemetryPayload::MergeVerdict {
                repo,
                pr,
                merge_mode,
                cycle_time_s,
            } => {
                fields.push((String::from("repo"), JsonValue::Str(repo.clone())));
                fields.push((String::from("pr"), JsonValue::Str(pr.clone())));
                fields.push((
                    String::from("merge_mode"),
                    JsonValue::Str(String::from(merge_mode.as_str())),
                ));
                fields.push((String::from("cycle_time_s"), float_json(*cycle_time_s)));
            }
            TelemetryPayload::FlakeEvent {
                repo,
                gate,
                test_name,
            } => {
                fields.push((String::from("repo"), JsonValue::Str(repo.clone())));
                fields.push((String::from("gate"), JsonValue::Str(gate.clone())));
                fields.push((String::from("test_name"), JsonValue::Str(test_name.clone())));
            }
            TelemetryPayload::FormalRun {
                repo,
                model,
                backend,
                passed,
                states_explored,
                cached,
                duration_s,
            } => {
                fields.push((String::from("repo"), JsonValue::Str(repo.clone())));
                fields.push((String::from("model"), JsonValue::Str(model.clone())));
                fields.push((String::from("backend"), JsonValue::Str(backend.clone())));
                fields.push((String::from("passed"), JsonValue::Bool(*passed)));
                fields.push((
                    String::from("states_explored"),
                    JsonValue::U64(*states_explored),
                ));
                fields.push((String::from("cached"), JsonValue::Bool(*cached)));
                fields.push((String::from("duration_s"), float_json(*duration_s)));
            }
        }
        JsonValue::Object(fields).to_json()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleCount {
    pub rule: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GateEfficiency {
    pub gate: String,
    pub runs: u64,
    pub failed_runs: u64,
    pub bite_catches: u64,
    pub defects_caught: u64,
    pub total_duration_s: f64,
    pub mean_duration_s: f64,
    pub p95_duration_s: f64,
    pub defects_per_hour: f64,
    pub prune_candidate: bool,
    pub recommendation: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatsSummary {
    pub total_events: u64,
    pub gate_runs_total: u64,
    pub bite_runs_total: u64,
    pub guard_decisions_total: u64,
    pub merge_verdicts_total: u64,
    pub agent_merges: u64,
    pub owner_merges: u64,
    pub wait_verdicts: u64,
    pub owner_interrupts_total: u64,
    pub flake_events: u64,
    pub autonomy_rate: Option<f64>,
    pub owner_interrupts_per_week: f64,
    pub mean_time_to_green_s: Option<f64>,
    pub top_guard_friction: Vec<RuleCount>,
    pub cache_hit_ratio: Option<f64>,
    pub flake_rate: Option<f64>,
    pub per_gate_efficiency: Vec<GateEfficiency>,
    pub formal_models_total: u64,
    pub formal_models_passing: u64,
    pub formal_states_explored: u64,
    pub formal_cached_runs: u64,
}

fn gate_efficiency_to_json(g: &GateEfficiency) -> JsonValue {
    JsonValue::Object(vec![
        (String::from("gate"), JsonValue::Str(g.gate.clone())),
        (String::from("runs"), JsonValue::U64(g.runs)),
        (String::from("failed_runs"), JsonValue::U64(g.failed_runs)),
        (String::from("bite_catches"), JsonValue::U64(g.bite_catches)),
        (
            String::from("defects_caught"),
            JsonValue::U64(g.defects_caught),
        ),
        (
            String::from("total_duration_s"),
            float_json(g.total_duration_s),
        ),
        (
            String::from("mean_duration_s"),
            float_json(g.mean_duration_s),
        ),
        (String::from("p95_duration_s"), float_json(g.p95_duration_s)),
        (
            String::from("defects_per_hour"),
            float_json(g.defects_per_hour),
        ),
        (
            String::from("prune_candidate"),
            JsonValue::Bool(g.prune_candidate),
        ),
        (
            String::from("recommendation"),
            JsonValue::Str(g.recommendation.clone()),
        ),
    ])
}

impl StatsSummary {
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn to_json(&self) -> String {
        let friction = self
            .top_guard_friction
            .iter()
            .map(|r| {
                JsonValue::Object(vec![
                    (String::from("rule"), JsonValue::Str(r.rule.clone())),
                    (String::from("count"), JsonValue::U64(r.count)),
                ])
            })
            .collect();
        let gates = self
            .per_gate_efficiency
            .iter()
            .map(gate_efficiency_to_json)
            .collect();
        JsonValue::Object(vec![
            (
                String::from("total_events"),
                JsonValue::U64(self.total_events),
            ),
            (
                String::from("gate_runs_total"),
                JsonValue::U64(self.gate_runs_total),
            ),
            (
                String::from("bite_runs_total"),
                JsonValue::U64(self.bite_runs_total),
            ),
            (
                String::from("guard_decisions_total"),
                JsonValue::U64(self.guard_decisions_total),
            ),
            (
                String::from("merge_verdicts_total"),
                JsonValue::U64(self.merge_verdicts_total),
            ),
            (
                String::from("agent_merges"),
                JsonValue::U64(self.agent_merges),
            ),
            (
                String::from("owner_merges"),
                JsonValue::U64(self.owner_merges),
            ),
            (
                String::from("wait_verdicts"),
                JsonValue::U64(self.wait_verdicts),
            ),
            (
                String::from("owner_interrupts_total"),
                JsonValue::U64(self.owner_interrupts_total),
            ),
            (
                String::from("flake_events"),
                JsonValue::U64(self.flake_events),
            ),
            (
                String::from("autonomy_rate"),
                opt_float_json(self.autonomy_rate),
            ),
            (
                String::from("owner_interrupts_per_week"),
                float_json(self.owner_interrupts_per_week),
            ),
            (
                String::from("mean_time_to_green_s"),
                opt_float_json(self.mean_time_to_green_s),
            ),
            (
                String::from("top_guard_friction"),
                JsonValue::Array(friction),
            ),
            (
                String::from("cache_hit_ratio"),
                opt_float_json(self.cache_hit_ratio),
            ),
            (String::from("flake_rate"), opt_float_json(self.flake_rate)),
            (String::from("per_gate_efficiency"), JsonValue::Array(gates)),
            (
                String::from("formal_models_total"),
                JsonValue::U64(self.formal_models_total),
            ),
            (
                String::from("formal_models_passing"),
                JsonValue::U64(self.formal_models_passing),
            ),
            (
                String::from("formal_states_explored"),
                JsonValue::U64(self.formal_states_explored),
            ),
            (
                String::from("formal_cached_runs"),
                JsonValue::U64(self.formal_cached_runs),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Ratchet Telemetry Stats (events={})",
            self.total_events
        );
        let autonomy = self
            .autonomy_rate
            .map_or_else(|| String::from("n/a"), |r| format!("{:.1}%", r * 100.0));
        let mttg = self
            .mean_time_to_green_s
            .map_or_else(|| String::from("n/a"), |s| format!("{s:.2}s"));
        let cache = self
            .cache_hit_ratio
            .map_or_else(|| String::from("n/a"), |r| format!("{:.1}%", r * 100.0));
        let flake = self
            .flake_rate
            .map_or_else(|| String::from("n/a"), |r| format!("{:.1}%", r * 100.0));
        let _ = writeln!(out, "  autonomy_rate:             {autonomy}");
        let _ = writeln!(
            out,
            "  owner_interrupts_per_week: {:.2} (total={})",
            self.owner_interrupts_per_week, self.owner_interrupts_total
        );
        let _ = writeln!(out, "  mean_time_to_green_s:      {mttg}");
        let _ = writeln!(out, "  cache_hit_ratio:           {cache}");
        let _ = writeln!(
            out,
            "  flake_rate:                {flake} (flakes={}, runs={})",
            self.flake_events, self.gate_runs_total
        );
        let _ = writeln!(
            out,
            "  formal_coverage:           {}/{} models passing (states={}, cached={})",
            self.formal_models_passing,
            self.formal_models_total,
            self.formal_states_explored,
            self.formal_cached_runs
        );
        if self.top_guard_friction.is_empty() {
            let _ = writeln!(out, "  top_guard_friction:        none");
        } else {
            let _ = writeln!(out, "  top_guard_friction:");
            for item in &self.top_guard_friction {
                let _ = writeln!(out, "    - {}: {}", item.rule, item.count);
            }
        }
        if self.per_gate_efficiency.is_empty() {
            let _ = writeln!(out, "  per_gate_efficiency:       none");
        } else {
            let _ = writeln!(out, "  per_gate_efficiency:");
            for g in &self.per_gate_efficiency {
                let flag = if g.prune_candidate {
                    format!(" [prune-candidate: {}]", g.recommendation)
                } else {
                    String::new()
                };
                let _ = writeln!(
                    out,
                    "    - {}: runs={} catches={} (failed={}, bites={}) total={:.2}s mean={:.2}s p95={:.2}s{flag}",
                    g.gate,
                    g.runs,
                    g.defects_caught,
                    g.failed_runs,
                    g.bite_catches,
                    g.total_duration_s,
                    g.mean_duration_s,
                    g.p95_duration_s
                );
            }
        }
        out
    }
}

fn float_json(value: f64) -> JsonValue {
    let cleaned = if value.is_finite() { value } else { 0.0 };
    let rounded = (cleaned * 10_000.0).round() / 10_000.0;
    let text = format!("{rounded:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    let normalized = if trimmed == "-0" || trimmed.is_empty() {
        "0"
    } else {
        trimmed
    };
    JsonValue::Float(String::from(normalized))
}

fn opt_float_json(value: Option<f64>) -> JsonValue {
    value.map_or(JsonValue::Null, float_json)
}

#[must_use]
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[must_use]
pub fn parse_proc_children_cpu_ticks(stat_line: &str) -> Option<u64> {
    let close = stat_line.rfind(')')?;
    let after = stat_line.get(close + 1..)?.trim_start();
    let mut fields = after.split_whitespace();
    let child_user: i64 = fields.nth(13)?.parse().ok()?;
    let child_sys: i64 = fields.next()?.parse().ok()?;
    let user_ticks = u64::try_from(child_user.max(0)).unwrap_or(0);
    let sys_ticks = u64::try_from(child_sys.max(0)).unwrap_or(0);
    Some(user_ticks.saturating_add(sys_ticks))
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn read_children_cpu_seconds_at(stat_path: &Path) -> f64 {
    fs::read_to_string(stat_path)
        .ok()
        .and_then(|s| parse_proc_children_cpu_ticks(&s))
        .map_or(0.0, |ticks| (ticks as f64) / 100.0)
}

#[must_use]
pub fn read_children_cpu_seconds() -> f64 {
    read_children_cpu_seconds_at(Path::new("/proc/self/stat"))
}

pub fn measure_child_cpu<T, F: FnOnce() -> T>(run: F) -> (T, f64) {
    let before = read_children_cpu_seconds();
    let out = run();
    let after = read_children_cpu_seconds();
    (out, (after - before).max(0.0))
}

#[must_use]
pub fn resolve_telemetry_dir(env_override: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(dir) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join(".ratchet").join("telemetry");
    }
    PathBuf::from(".ratchet").join("telemetry")
}

#[must_use]
pub fn default_telemetry_dir() -> PathBuf {
    let env_dir = std::env::var("RATCHET_TELEMETRY_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_telemetry_dir(env_dir.as_deref(), home.as_deref())
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[must_use]
pub fn parse_timestamp_str(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Ok(epoch) = s.parse::<u64>() {
        return Some(epoch);
    }
    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hour, min, sec) = if bytes.len() >= 19
        && matches!(bytes[10], b'T' | b' ')
        && bytes[13] == b':'
        && bytes[16] == b':'
    {
        let h: i64 = s.get(11..13)?.parse().ok()?;
        let m: i64 = s.get(14..16)?.parse().ok()?;
        let sc: i64 = s.get(17..19)?.parse().ok()?;
        if h >= 24 || m >= 60 || sc >= 60 {
            return None;
        }
        (h, m, sc)
    } else {
        (0, 0, 0)
    };
    let total = days_from_civil(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec;
    u64::try_from(total).ok()
}

fn req_str(obj: &JsonValue, key: &str) -> Result<String, TelemetryError> {
    let val = obj
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TelemetryError::InvalidSchema(format!("missing non-empty '{key}'")))?;
    Ok(val.to_owned())
}

fn opt_str(obj: &JsonValue, key: &str) -> String {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .map_or_else(String::new, str::to_owned)
}

fn non_neg_f64(obj: &JsonValue, key: &str, default: Option<f64>) -> Result<f64, TelemetryError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => default
            .ok_or_else(|| TelemetryError::InvalidSchema(format!("missing numeric field '{key}'"))),
        Some(v) => {
            let n = v.as_f64().ok_or_else(|| {
                TelemetryError::InvalidSchema(format!("'{key}' must be a number"))
            })?;
            if !n.is_finite() || n < 0.0 {
                return Err(TelemetryError::InvalidSchema(format!(
                    "'{key}' must be finite and non-negative"
                )));
            }
            Ok(n)
        }
    }
}

fn parse_ts_field(obj: &JsonValue, default_ts: u64) -> Result<u64, TelemetryError> {
    match obj.get("ts") {
        None | Some(JsonValue::Null) => Ok(default_ts),
        Some(JsonValue::Str(s)) => parse_timestamp_str(s)
            .ok_or_else(|| TelemetryError::InvalidSchema(format!("invalid ts '{s}'"))),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| TelemetryError::InvalidSchema(String::from("'ts' must be u64 or ISO"))),
    }
}

fn parse_pr_field(obj: &JsonValue) -> Result<String, TelemetryError> {
    match obj.get("pr") {
        Some(JsonValue::Str(s)) if !s.trim().is_empty() => Ok(s.trim().to_owned()),
        Some(v) if v.as_u64().is_some() => Ok(v.as_u64().unwrap_or(0).to_string()),
        _ => Err(TelemetryError::InvalidSchema(String::from(
            "missing non-empty 'pr'",
        ))),
    }
}

fn parse_gate_run_payload(
    val: &JsonValue,
    repo: String,
) -> Result<TelemetryPayload, TelemetryError> {
    let gate = req_str(val, "gate")?;
    let status = req_str(val, "status")?;
    let duration_s = non_neg_f64(val, "duration_s", None)?;
    let cache_hit = match val.get("cache_hit") {
        None | Some(JsonValue::Null) => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| {
            TelemetryError::InvalidSchema(String::from("'cache_hit' must be boolean"))
        })?),
    };
    let caught_defect = match val.get("caught_defect") {
        None | Some(JsonValue::Null) => matches!(status.as_str(), "fail" | "failed"),
        Some(v) => v.as_bool().ok_or_else(|| {
            TelemetryError::InvalidSchema(String::from("'caught_defect' must be boolean"))
        })?,
    };
    Ok(TelemetryPayload::GateRun {
        repo,
        branch: opt_str(val, "branch"),
        gate,
        tier: opt_str(val, "tier"),
        status,
        duration_s,
        cache_hit,
        caught_defect,
    })
}

fn parse_formal_run_payload(
    val: &JsonValue,
    repo: String,
) -> Result<TelemetryPayload, TelemetryError> {
    let model = req_str(val, "model")?;
    let backend = opt_str(val, "backend");
    let passed = val
        .get("passed")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| TelemetryError::InvalidSchema(String::from("'passed' must be boolean")))?;
    let states_explored = match val.get("states_explored") {
        None | Some(JsonValue::Null) => 0,
        Some(v) => v.as_u64().ok_or_else(|| {
            TelemetryError::InvalidSchema(String::from("'states_explored' must be u64"))
        })?,
    };
    let cached = match val.get("cached") {
        None | Some(JsonValue::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            TelemetryError::InvalidSchema(String::from("'cached' must be boolean"))
        })?,
    };
    Ok(TelemetryPayload::FormalRun {
        repo,
        model,
        backend,
        passed,
        states_explored,
        cached,
        duration_s: non_neg_f64(val, "duration_s", Some(0.0))?,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_event_json(raw: &str, default_ts: u64) -> Result<TelemetryEvent, TelemetryError> {
    let val = parse_json(raw).map_err(|e| TelemetryError::InvalidJson(e.to_string()))?;
    if val.as_object().is_none() {
        return Err(TelemetryError::InvalidSchema(String::from(
            "event must be a JSON object",
        )));
    }
    let version = match val.get("version") {
        None | Some(JsonValue::Null) => TELEMETRY_SCHEMA_VERSION,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                TelemetryError::InvalidSchema(String::from("'version' must be integer 1"))
            })?;
            if n != u64::from(TELEMETRY_SCHEMA_VERSION) {
                return Err(TelemetryError::InvalidSchema(format!(
                    "unsupported version {n}"
                )));
            }
            TELEMETRY_SCHEMA_VERSION
        }
    };
    let ts = parse_ts_field(&val, default_ts)?;
    let kind = req_str(&val, "kind")?;
    let repo = req_str(&val, "repo")?;
    let payload = match kind.as_str() {
        "gate_run" => parse_gate_run_payload(&val, repo)?,
        "bite_run" => TelemetryPayload::BiteRun {
            repo,
            gate: req_str(&val, "gate")?,
            bite: req_str(&val, "bite")?,
            passed: val
                .get("passed")
                .and_then(JsonValue::as_bool)
                .ok_or_else(|| {
                    TelemetryError::InvalidSchema(String::from("'passed' must be boolean"))
                })?,
            duration_s: non_neg_f64(&val, "duration_s", Some(0.0))?,
        },
        "guard_decision" => {
            let action_raw = req_str(&val, "action")?;
            let action = GuardAction::parse(&action_raw).ok_or_else(|| {
                TelemetryError::InvalidSchema(format!("invalid guard action '{action_raw}'"))
            })?;
            let latency_ms = match val.get("latency_ms") {
                None | Some(JsonValue::Null) => 0,
                Some(v) => v.as_u64().ok_or_else(|| {
                    TelemetryError::InvalidSchema(String::from("'latency_ms' must be u64"))
                })?,
            };
            TelemetryPayload::GuardDecision {
                repo,
                rule: req_str(&val, "rule")?,
                action,
                latency_ms,
            }
        }
        "merge_verdict" => {
            let mode_raw = req_str(&val, "merge_mode")?;
            let merge_mode = MergeMode::parse(&mode_raw).ok_or_else(|| {
                TelemetryError::InvalidSchema(format!("invalid merge_mode '{mode_raw}'"))
            })?;
            TelemetryPayload::MergeVerdict {
                repo,
                pr: parse_pr_field(&val)?,
                merge_mode,
                cycle_time_s: non_neg_f64(&val, "cycle_time_s", Some(0.0))?,
            }
        }
        "flake_event" => TelemetryPayload::FlakeEvent {
            repo,
            gate: req_str(&val, "gate")?,
            test_name: req_str(&val, "test_name")?,
        },
        "formal_run" => parse_formal_run_payload(&val, repo)?,
        other => {
            return Err(TelemetryError::InvalidSchema(format!(
                "unknown event kind '{other}'"
            )));
        }
    };
    Ok(TelemetryEvent {
        version,
        ts,
        payload,
    })
}

fn write_append_line(dest: &Path, line: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(dest)?;
    writeln!(file, "{line}")
}

#[allow(clippy::missing_errors_doc)]
pub fn append_event(dir: &Path, event: &TelemetryEvent) -> Result<PathBuf, TelemetryError> {
    fs::create_dir_all(dir).map_err(|e| TelemetryError::Io(e.to_string()))?;
    let dest = dir.join(EVENTS_FILENAME);
    write_append_line(&dest, &event.to_json()).map_err(|e| TelemetryError::Io(e.to_string()))?;
    Ok(dest)
}

#[allow(clippy::missing_errors_doc)]
pub fn append_repo_telemetry(
    repo_root: &Path,
    event: &TelemetryEvent,
) -> Result<PathBuf, TelemetryError> {
    let dir = repo_root.join(".ratchet");
    fs::create_dir_all(&dir).map_err(|e| TelemetryError::Io(e.to_string()))?;
    let dest = dir.join("telemetry.jsonl");
    write_append_line(&dest, &event.to_json()).map_err(|e| TelemetryError::Io(e.to_string()))?;
    Ok(dest)
}

#[allow(clippy::cast_precision_loss)]
pub fn emit_gate_run_telemetry(
    repo_root: &Path,
    project_name: &str,
    gate_name: &str,
    tier: &str,
    passed: bool,
    duration_ms: u64,
    cache_hit: bool,
) {
    let repo = if project_name.trim().is_empty() {
        infer_repo_name(repo_root)
    } else {
        project_name.trim().to_owned()
    };
    let branch = crate::git::git_dirs(repo_root)
        .and_then(|d| crate::git::read_head(&d.git_dir))
        .and_then(|h| h.branch().map(str::to_owned))
        .unwrap_or_default();
    let event = TelemetryEvent {
        version: TELEMETRY_SCHEMA_VERSION,
        ts: now_epoch_secs(),
        payload: TelemetryPayload::GateRun {
            repo,
            branch,
            gate: gate_name.to_owned(),
            tier: tier.to_owned(),
            status: String::from(if passed { "pass" } else { "fail" }),
            duration_s: (duration_ms as f64) / 1000.0,
            cache_hit: Some(cache_hit),
            caught_defect: !passed,
        },
    };
    let _ = append_repo_telemetry(repo_root, &event);
}

fn read_events_file(path: &Path) -> Vec<TelemetryEvent> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(event) = parse_event_json(trimmed, 0) {
            out.push(event);
        }
    }
    out
}

#[must_use]
pub fn read_events(dir: &Path) -> Vec<TelemetryEvent> {
    read_events_file(&dir.join(EVENTS_FILENAME))
}

#[must_use]
pub fn ingest_telemetry_jsonl(path: &Path) -> Vec<TelemetryEvent> {
    read_events_file(path)
}

fn parse_bite_timing_row(val: &JsonValue, repo_name: &str, ts: u64) -> Option<TelemetryEvent> {
    let gate = val
        .get("gate")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())?;
    let bite = val
        .get("bite")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())?;
    let duration_s = val
        .get("seconds")
        .or_else(|| val.get("duration_s"))
        .and_then(JsonValue::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(0.0);
    let passed = val
        .get("passed")
        .and_then(JsonValue::as_bool)
        .unwrap_or_else(|| {
            !matches!(
                val.get("status").and_then(JsonValue::as_str),
                Some("red" | "fail" | "failed")
            )
        });
    Some(TelemetryEvent {
        version: TELEMETRY_SCHEMA_VERSION,
        ts,
        payload: TelemetryPayload::BiteRun {
            repo: repo_name.to_owned(),
            gate: gate.to_owned(),
            bite: bite.to_owned(),
            passed,
            duration_s,
        },
    })
}

#[must_use]
pub fn ingest_timing_jsonl(path: &Path, repo_name: &str) -> Vec<TelemetryEvent> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = parse_json(trimmed) else {
            continue;
        };
        let ts = ["at", "ts"]
            .into_iter()
            .find_map(|key| match val.get(key)? {
                JsonValue::Str(s) => parse_timestamp_str(s),
                other => other.as_u64(),
            })
            .unwrap_or(0);
        let kind = val.get("kind").and_then(JsonValue::as_str);
        if kind == Some("fault") || val.get("bite").is_some() {
            if let Some(ev) = parse_bite_timing_row(&val, repo_name, ts) {
                out.push(ev);
            }
            continue;
        }
        let Some(gate) = val
            .get("key")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(duration_s) = val
            .get("seconds")
            .and_then(JsonValue::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
        else {
            continue;
        };
        let exit_code = val.get("exit").and_then(JsonValue::as_i64).unwrap_or(0);
        let status = val.get("status").and_then(JsonValue::as_str).map_or_else(
            || {
                if exit_code == 0 {
                    String::from("pass")
                } else {
                    String::from("fail")
                }
            },
            str::to_owned,
        );
        let caught_defect = matches!(status.as_str(), "fail" | "failed") || exit_code != 0;
        let cache_hit = val.get("cache_hit").and_then(JsonValue::as_bool);
        let tier = opt_str(&val, "tier");
        out.push(TelemetryEvent {
            version: TELEMETRY_SCHEMA_VERSION,
            ts,
            payload: TelemetryPayload::GateRun {
                repo: repo_name.to_owned(),
                branch: opt_str(&val, "branch"),
                gate: gate.to_owned(),
                tier,
                status,
                duration_s,
                cache_hit,
                caught_defect,
            },
        });
    }
    out
}

#[must_use]
pub fn ingest_events_tsv(path: &Path, repo_name: &str) -> Vec<TelemetryEvent> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() < 4 || cols[0].eq_ignore_ascii_case("date") {
            continue;
        }
        let ts = parse_timestamp_str(cols[0]).unwrap_or(0);
        let event_kind = cols[1].trim();
        let sign = cols[2].trim();
        let status = cols[3].trim();
        let payload = match event_kind {
            "flake" => TelemetryPayload::FlakeEvent {
                repo: repo_name.to_owned(),
                gate: sign.to_owned(),
                test_name: status.to_owned(),
            },
            "guard" => TelemetryPayload::GuardDecision {
                repo: repo_name.to_owned(),
                rule: sign.to_owned(),
                action: GuardAction::parse(status).unwrap_or(GuardAction::Deny),
                latency_ms: 0,
            },
            "merge" => TelemetryPayload::MergeVerdict {
                repo: repo_name.to_owned(),
                pr: sign.to_owned(),
                merge_mode: MergeMode::parse(status).unwrap_or(MergeMode::Owner),
                cycle_time_s: 0.0,
            },
            other => TelemetryPayload::GuardDecision {
                repo: repo_name.to_owned(),
                rule: format!("{other}:{sign}"),
                action: GuardAction::parse(status).unwrap_or(GuardAction::Allow),
                latency_ms: 0,
            },
        };
        out.push(TelemetryEvent {
            version: TELEMETRY_SCHEMA_VERSION,
            ts,
            payload,
        });
    }
    out
}

#[must_use]
pub fn infer_repo_name(repo_root: &Path) -> String {
    repo_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("repo")
        .to_owned()
}

#[must_use]
pub fn ingest_formal_cache(path: &Path, repo_name: &str) -> Vec<TelemetryEvent> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = parse_json(&text) else {
        return Vec::new();
    };
    let Some(entries) = val.get("entries").and_then(JsonValue::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (_key, rec) in entries {
        let Some(model) = rec
            .get("name")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let passed = rec
            .get("passed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let states_explored = rec
            .get("states_explored")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        let backend = opt_str(rec, "backend");
        out.push(TelemetryEvent {
            version: TELEMETRY_SCHEMA_VERSION,
            ts: 0,
            payload: TelemetryPayload::FormalRun {
                repo: repo_name.to_owned(),
                model: model.to_owned(),
                backend,
                passed,
                states_explored,
                cached: true,
                duration_s: 0.0,
            },
        });
    }
    out
}

#[must_use]
pub fn ingest_repo_local(repo_root: &Path, repo_name: &str) -> Vec<TelemetryEvent> {
    let mut out = ingest_timing_jsonl(&repo_root.join(".ratchet/timing.jsonl"), repo_name);
    out.extend(ingest_timing_jsonl(
        &repo_root.join(".ratchet/bite-timing.jsonl"),
        repo_name,
    ));
    out.extend(ingest_telemetry_jsonl(&repo_root.join(REPO_TELEMETRY_REL)));
    out.extend(ingest_events_tsv(
        &repo_root.join(".ratchet/events.tsv"),
        repo_name,
    ));
    out.extend(ingest_formal_cache(
        &repo_root.join(".ratchet/formal-cache.json"),
        repo_name,
    ));
    out
}

#[derive(Default)]
struct GateBucket {
    runs: u64,
    failed_runs: u64,
    bite_catches: u64,
    total_duration_s: f64,
    durations: Vec<f64>,
}

#[derive(Default)]
struct StatsAccumulator {
    total_events: u64,
    gate_runs_total: u64,
    bite_runs_total: u64,
    guard_decisions_total: u64,
    merge_verdicts_total: u64,
    agent_merges: u64,
    owner_merges: u64,
    wait_verdicts: u64,
    denied_guards: u64,
    flake_events: u64,
    cache_hits: u64,
    cache_measured: u64,
    green_cycle_sum: f64,
    green_cycle_count: u64,
    gate_fail_since: BTreeMap<(String, String, String), u64>,
    gate_recovery_sum: f64,
    gate_recovery_count: u64,
    gate_pass_duration_sum: f64,
    gate_pass_count: u64,
    min_ts: Option<u64>,
    max_ts: Option<u64>,
    friction_counts: BTreeMap<String, u64>,
    gate_agg: BTreeMap<String, GateBucket>,
    formal_models: BTreeMap<String, bool>,
    formal_states_explored: u64,
    formal_cached_runs: u64,
}

impl StatsAccumulator {
    fn observe(&mut self, ev: &TelemetryEvent) {
        self.total_events += 1;
        if ev.ts > 0 {
            self.min_ts = Some(self.min_ts.map_or(ev.ts, |m| m.min(ev.ts)));
            self.max_ts = Some(self.max_ts.map_or(ev.ts, |m| m.max(ev.ts)));
        }
        match &ev.payload {
            TelemetryPayload::GateRun {
                repo,
                branch,
                gate,
                duration_s,
                cache_hit,
                caught_defect,
                ..
            } => {
                self.gate_runs_total += 1;
                if let Some(hit) = cache_hit {
                    self.cache_measured += 1;
                    if *hit {
                        self.cache_hits += 1;
                    }
                }
                let entry = self.gate_agg.entry(gate.clone()).or_default();
                entry.runs += 1;
                let key = (repo.clone(), branch.clone(), gate.clone());
                if *caught_defect {
                    entry.failed_runs += 1;
                    self.gate_fail_since.entry(key).or_insert(ev.ts);
                } else {
                    self.gate_pass_duration_sum += *duration_s;
                    self.gate_pass_count += 1;
                    if let Some(fail_ts) = self.gate_fail_since.remove(&key) {
                        #[allow(clippy::cast_precision_loss)]
                        let elapsed = ev.ts.saturating_sub(fail_ts) as f64;
                        let recovery = if elapsed > 0.0 { elapsed } else { *duration_s };
                        self.gate_recovery_sum += recovery;
                        self.gate_recovery_count += 1;
                    }
                }
                entry.total_duration_s += *duration_s;
                entry.durations.push(*duration_s);
            }
            TelemetryPayload::BiteRun { gate, passed, .. } => {
                self.bite_runs_total += 1;
                if *passed {
                    self.gate_agg.entry(gate.clone()).or_default().bite_catches += 1;
                }
            }
            TelemetryPayload::GuardDecision { rule, action, .. } => {
                self.guard_decisions_total += 1;
                if *action == GuardAction::Deny {
                    self.denied_guards += 1;
                    *self.friction_counts.entry(rule.clone()).or_insert(0) += 1;
                }
            }
            TelemetryPayload::MergeVerdict {
                merge_mode,
                cycle_time_s,
                ..
            } => {
                self.merge_verdicts_total += 1;
                match merge_mode {
                    MergeMode::Agent => self.agent_merges += 1,
                    MergeMode::Owner => self.owner_merges += 1,
                    MergeMode::Wait => self.wait_verdicts += 1,
                }
                if *merge_mode != MergeMode::Wait && *cycle_time_s > 0.0 {
                    self.green_cycle_sum += *cycle_time_s;
                    self.green_cycle_count += 1;
                }
            }
            TelemetryPayload::FlakeEvent { .. } => self.flake_events += 1,
            TelemetryPayload::FormalRun {
                model,
                passed,
                states_explored,
                cached,
                ..
            } => {
                self.formal_models.insert(model.clone(), *passed);
                self.formal_states_explored =
                    self.formal_states_explored.saturating_add(*states_explored);
                if *cached {
                    self.formal_cached_runs += 1;
                }
            }
        }
    }
}

fn compute_p95(durations: &mut [f64]) -> f64 {
    if durations.is_empty() {
        return 0.0;
    }
    durations.sort_by(f64::total_cmp);
    let idx = (durations.len() * 95)
        .div_ceil(100)
        .saturating_sub(1)
        .min(durations.len() - 1);
    durations[idx]
}

#[allow(clippy::cast_precision_loss)]
fn build_gate_efficiency(gate_agg: BTreeMap<String, GateBucket>) -> Vec<GateEfficiency> {
    let mut rows: Vec<GateEfficiency> = gate_agg
        .into_iter()
        .map(|(gate, mut bucket)| {
            let runs = bucket.runs;
            let defects_caught = bucket.failed_runs + bucket.bite_catches;
            let total_duration_s = bucket.total_duration_s;
            let mean_duration_s = if runs > 0 {
                total_duration_s / (runs as f64)
            } else {
                0.0
            };
            let p95_duration_s = compute_p95(&mut bucket.durations);
            let defects_per_hour = if total_duration_s > 0.0 {
                (defects_caught as f64) / (total_duration_s / 3600.0)
            } else {
                0.0
            };
            let prune_candidate = runs >= PRUNE_MIN_RUNS
                && !is_prune_exempt_gate(&gate)
                && defects_caught == 0
                && total_duration_s >= PRUNE_CANDIDATE_SECONDS;
            let recommendation = if prune_candidate {
                format!(
                    "prune or demote to tier 2 (0 catches across {runs} runs, {total_duration_s:.1}s total, p95={p95_duration_s:.1}s)"
                )
            } else {
                String::from("keep")
            };
            GateEfficiency {
                gate,
                runs,
                failed_runs: bucket.failed_runs,
                bite_catches: bucket.bite_catches,
                defects_caught,
                total_duration_s,
                mean_duration_s,
                p95_duration_s,
                defects_per_hour,
                prune_candidate,
                recommendation,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.prune_candidate
            .cmp(&a.prune_candidate)
            .then_with(|| b.total_duration_s.total_cmp(&a.total_duration_s))
            .then_with(|| a.gate.cmp(&b.gate))
    });
    rows
}

#[allow(clippy::cast_precision_loss)]
#[must_use]
pub fn compute_stats(
    events: &[TelemetryEvent],
    repo_filter: Option<&str>,
    since_days: Option<u64>,
    now_ts: u64,
) -> StatsSummary {
    let cutoff = since_days.map(|days| now_ts.saturating_sub(days.saturating_mul(SECONDS_PER_DAY)));
    let mut acc = StatsAccumulator::default();
    for ev in events {
        if let Some(target) = repo_filter
            && ev.repo() != target
        {
            continue;
        }
        if let Some(min_allowed) = cutoff
            && ev.ts < min_allowed
        {
            continue;
        }
        acc.observe(ev);
    }
    let owner_interrupts_total = acc.owner_merges + acc.denied_guards;
    let weeks = if let Some(days) = since_days {
        ((days as f64) / 7.0).max(1.0 / 7.0)
    } else if let (Some(lo), Some(hi)) = (acc.min_ts, acc.max_ts) {
        ((hi.saturating_sub(lo) as f64) / SECONDS_PER_WEEK).max(1.0)
    } else {
        1.0
    };
    let mut top_guard_friction: Vec<RuleCount> = acc
        .friction_counts
        .into_iter()
        .map(|(rule, count)| RuleCount { rule, count })
        .collect();
    top_guard_friction.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.rule.cmp(&b.rule)));
    top_guard_friction.truncate(10);

    StatsSummary {
        total_events: acc.total_events,
        gate_runs_total: acc.gate_runs_total,
        bite_runs_total: acc.bite_runs_total,
        guard_decisions_total: acc.guard_decisions_total,
        merge_verdicts_total: acc.merge_verdicts_total,
        agent_merges: acc.agent_merges,
        owner_merges: acc.owner_merges,
        wait_verdicts: acc.wait_verdicts,
        owner_interrupts_total,
        flake_events: acc.flake_events,
        autonomy_rate: if acc.merge_verdicts_total > 0 {
            Some((acc.agent_merges as f64) / (acc.merge_verdicts_total as f64))
        } else {
            None
        },
        owner_interrupts_per_week: (owner_interrupts_total as f64) / weeks,
        mean_time_to_green_s: if acc.green_cycle_count > 0 {
            Some(acc.green_cycle_sum / (acc.green_cycle_count as f64))
        } else if acc.gate_recovery_count > 0 {
            Some(acc.gate_recovery_sum / (acc.gate_recovery_count as f64))
        } else if acc.gate_pass_count > 0 {
            Some(acc.gate_pass_duration_sum / (acc.gate_pass_count as f64))
        } else {
            None
        },
        top_guard_friction,
        cache_hit_ratio: if acc.cache_measured > 0 {
            Some((acc.cache_hits as f64) / (acc.cache_measured as f64))
        } else {
            None
        },
        flake_rate: if acc.gate_runs_total > 0 {
            Some((acc.flake_events as f64) / (acc.gate_runs_total as f64))
        } else {
            None
        },
        per_gate_efficiency: build_gate_efficiency(acc.gate_agg),
        formal_models_total: acc.formal_models.len() as u64,
        formal_models_passing: acc.formal_models.values().filter(|&&p| p).count() as u64,
        formal_states_explored: acc.formal_states_explored,
        formal_cached_runs: acc.formal_cached_runs,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        GuardAction, MergeMode, PRUNE_EXEMPT_GATES, PRUNE_MIN_RUNS, TelemetryError, TelemetryEvent,
        TelemetryPayload, append_event, append_repo_telemetry, compute_stats,
        default_telemetry_dir, float_json, infer_repo_name, ingest_events_tsv, ingest_formal_cache,
        ingest_repo_local, ingest_timing_jsonl, is_prune_exempt_gate, now_epoch_secs,
        parse_event_json, parse_timestamp_str, read_events, resolve_telemetry_dir,
    };

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-telemetry-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn resolves_dirs_and_timestamps_correctly() {
        assert_eq!(
            resolve_telemetry_dir(Some("/custom/tel"), Some("/home/u")),
            PathBuf::from("/custom/tel")
        );
        assert_eq!(
            resolve_telemetry_dir(Some("  "), Some("/home/u")),
            PathBuf::from("/home/u/.ratchet/telemetry")
        );
        assert_eq!(
            resolve_telemetry_dir(None, None),
            PathBuf::from(".ratchet/telemetry")
        );
        assert!(!default_telemetry_dir().as_os_str().is_empty());
        assert!(now_epoch_secs() > 0);
        assert_eq!(
            infer_repo_name(&PathBuf::from("/tmp/demo-repo")),
            "demo-repo"
        );
        assert_eq!(infer_repo_name(&PathBuf::from("/")), "repo");

        assert_eq!(parse_timestamp_str("1970-01-01"), Some(0));
        assert_eq!(parse_timestamp_str("1970-01-01T00:01:05Z"), Some(65));
        assert_eq!(
            parse_timestamp_str("2026-03-15 12:30:00"),
            Some(1_773_577_800)
        );
        assert_eq!(parse_timestamp_str("1700000000"), Some(1_700_000_000));
        assert_eq!(parse_timestamp_str("bad"), None);
        assert_eq!(parse_timestamp_str("2026-13-01"), None);
        assert_eq!(parse_timestamp_str("2026-01-32"), None);
        assert_eq!(parse_timestamp_str("2026-01-01T25:00:00Z"), None);
        assert_eq!(parse_timestamp_str("1969-12-31"), None);
        assert_eq!(float_json(f64::NAN).to_json(), "0");
        assert_eq!(float_json(-0.0).to_json(), "0");
    }

    #[test]
    fn parses_roundtrips_and_validates_all_event_kinds() -> Result<(), Box<dyn std::error::Error>> {
        let samples = [
            r#"{"version":1,"ts":1000,"kind":"gate_run","repo":"alpha","branch":"main","gate":"lint","tier":"0","status":"pass","duration_s":1.25,"cache_hit":true,"caught_defect":false}"#,
            r#"{"kind":"gate_run","repo":"alpha","gate":"slow-check","status":"fail","duration_s":5.0}"#,
            r#"{"ts":"2026-03-01T00:00:00Z","kind":"bite_run","repo":"alpha","gate":"lint","bite":"unused","passed":true,"duration_s":0.5}"#,
            r#"{"kind":"guard_decision","repo":"alpha","rule":"thresholds","action":"deny","latency_ms":4}"#,
            r#"{"kind":"guard_decision","repo":"alpha","rule":"ok-rule","action":"ask"}"#,
            r#"{"kind":"guard_decision","repo":"alpha","rule":"allow-rule","action":"allow"}"#,
            r#"{"kind":"merge_verdict","repo":"alpha","pr":42,"merge_mode":"agent","cycle_time_s":120.5}"#,
            r#"{"kind":"merge_verdict","repo":"alpha","pr":"43","merge_mode":"owner","cycle_time_s":300}"#,
            r#"{"kind":"merge_verdict","repo":"alpha","pr":"44","merge_mode":"wait"}"#,
            r#"{"kind":"flake_event","repo":"alpha","gate":"test","test_name":"test_race"}"#,
            r#"{"kind":"formal_run","repo":"alpha","model":"mutex","backend":"tla","passed":true,"states_explored":12,"cached":true,"duration_s":0.2}"#,
            r#"{"kind":"formal_run","repo":"alpha","model":"lock","passed":false}"#,
        ];

        let dir = temp_dir("roundtrip");
        for raw in samples {
            let parsed = parse_event_json(raw, 2000)?;
            let serialized = parsed.to_json();
            let reparsed = parse_event_json(&serialized, 2000)?;
            assert_eq!(parsed, reparsed);
            append_event(&dir, &parsed)?;
        }
        let loaded = read_events(&dir);
        assert_eq!(loaded.len(), samples.len());
        assert_eq!(loaded[0].repo(), "alpha");
        assert_eq!(loaded[0].kind(), "gate_run");
        assert_eq!(loaded[2].kind(), "bite_run");
        assert_eq!(loaded[3].kind(), "guard_decision");
        assert_eq!(loaded[6].kind(), "merge_verdict");
        assert_eq!(loaded[9].kind(), "flake_event");
        assert_eq!(loaded[10].kind(), "formal_run");
        assert_eq!(loaded[10].repo(), "alpha");
        assert_eq!(GuardAction::Allow.as_str(), "allow");
        assert_eq!(GuardAction::Ask.as_str(), "ask");
        assert_eq!(GuardAction::Deny.as_str(), "deny");
        assert_eq!(GuardAction::parse("nope"), None);
        assert_eq!(MergeMode::Agent.as_str(), "agent");
        assert_eq!(MergeMode::Owner.as_str(), "owner");
        assert_eq!(MergeMode::Wait.as_str(), "wait");
        assert_eq!(MergeMode::parse("nope"), None);

        let _ = fs::write(dir.join("events.jsonl"), "\nnot-json\n");
        assert_eq!(read_events(&dir).len(), 0);
        assert_eq!(read_events(&dir.join("missing")).len(), 0);

        let blocker = dir.join("blocker");
        let _ = fs::write(&blocker, "x");
        assert!(matches!(
            append_event(&blocker, &loaded[0]),
            Err(TelemetryError::Io(_))
        ));
        let dir_as_file = dir.join("nested");
        let _ = fs::create_dir_all(dir_as_file.join("events.jsonl"));
        assert!(matches!(
            append_event(&dir_as_file, &loaded[0]),
            Err(TelemetryError::Io(_))
        ));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_invalid_event_payloads_and_formats_errors() {
        let bad_cases = [
            "not json",
            "[]",
            r#"{"repo":"r"}"#,
            r#"{"version":"1","kind":"flake_event","repo":"r","gate":"g","test_name":"t"}"#,
            r#"{"version":2,"kind":"flake_event","repo":"r","gate":"g","test_name":"t"}"#,
            r#"{"ts":"bad","kind":"flake_event","repo":"r","gate":"g","test_name":"t"}"#,
            r#"{"ts":-1,"kind":"flake_event","repo":"r","gate":"g","test_name":"t"}"#,
            r#"{"kind":"unknown","repo":"r"}"#,
            r#"{"kind":"gate_run","repo":"r","gate":"g","status":"pass"}"#,
            r#"{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":"x"}"#,
            r#"{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":-1}"#,
            r#"{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":1,"cache_hit":"yes"}"#,
            r#"{"kind":"gate_run","repo":"r","gate":"g","status":"pass","duration_s":1,"caught_defect":1}"#,
            r#"{"kind":"bite_run","repo":"r","gate":"g","bite":"b","passed":"yes"}"#,
            r#"{"kind":"guard_decision","repo":"r","rule":"x","action":"bogus"}"#,
            r#"{"kind":"guard_decision","repo":"r","rule":"x","action":"deny","latency_ms":"fast"}"#,
            r#"{"kind":"merge_verdict","repo":"r","pr":"1","merge_mode":"bogus"}"#,
            r#"{"kind":"merge_verdict","repo":"r","merge_mode":"agent"}"#,
            r#"{"kind":"formal_run","repo":"r","model":"m","passed":"yes"}"#,
            r#"{"kind":"formal_run","repo":"r","model":"m","passed":true,"states_explored":"x"}"#,
            r#"{"kind":"formal_run","repo":"r","model":"m","passed":true,"cached":"yes"}"#,
        ];
        for raw in bad_cases {
            assert!(
                parse_event_json(raw, 100).is_err(),
                "expected error for {raw}"
            );
        }
        assert_ne!(
            TelemetryError::InvalidJson(String::from("bad")).to_string(),
            ""
        );
        assert_ne!(
            TelemetryError::InvalidSchema(String::from("bad")).to_string(),
            ""
        );
        assert_ne!(TelemetryError::Io(String::from("boom")).to_string(), "");
    }

    #[test]
    fn ingests_repo_local_timing_and_events_tsv() {
        let dir = temp_dir("ingest");
        let state = dir.join(".ratchet");
        let _ = fs::create_dir_all(&state);
        let timing = "\nnot-json\n\
            {\"kind\":\"fault\",\"gate\":\"lint\",\"bite\":\"b1\",\"seconds\":1.2,\"at\":\"2026-03-01T10:00:00Z\"}\n\
            {\"kind\":\"fault\",\"bite\":\"missing-gate\",\"seconds\":1.0}\n\
            {\"kind\":\"fault\",\"gate\":\"missing-bite\",\"seconds\":1.0}\n\
            {\"key\":\"\",\"seconds\":1.0}\n\
            {\"key\":\"no-secs\"}\n\
            {\"key\":\"lint\",\"seconds\":2.5,\"exit\":0,\"at\":\"2026-03-01T10:05:00Z\",\"cache_hit\":true}\n\
            {\"key\":\"test\",\"seconds\":4.0,\"exit\":1,\"at\":\"2026-03-01T10:06:00Z\"}\n\
            {\"key\":\"slow\",\"seconds\":45.0,\"status\":\"over\",\"exit\":0}\n";
        let _ = fs::write(state.join("timing.jsonl"), timing);
        let tsv = "\ndate\tevent\tsign\tstatus\n\
            short\trow\n\
            2026-03-01\tflake\ttest\ttest_flaky\n\
            2026-03-01\tguard\tthresholds\tdeny\n\
            2026-03-01\tmerge\t99\tagent\n\
            2026-03-01\tdrift\thotspot:a.py\tdeclined\n";
        let _ = fs::write(state.join("events.tsv"), tsv);
        let _ = fs::write(
            state.join("formal-cache.json"),
            r#"{"version":1,"entries":{"k1":{"name":"mutex","backend":"tla","passed":true,"states_explored":10},"k2":{"name":"","passed":false}}}"#,
        );

        let mut local = ingest_repo_local(&dir, "demo");
        assert_eq!(local.len(), 9);
        local.push(TelemetryEvent {
            version: 1,
            ts: 0,
            payload: TelemetryPayload::FormalRun {
                repo: String::from("demo"),
                model: String::from("uncached_model"),
                backend: String::from("tla"),
                passed: false,
                states_explored: 5,
                cached: false,
                duration_s: 0.1,
            },
        });
        let formal_stats = compute_stats(&local, Some("demo"), None, 1_800_000_000);
        assert_eq!(formal_stats.formal_models_total, 2);
        assert_eq!(formal_stats.formal_models_passing, 1);
        assert_eq!(formal_stats.formal_states_explored, 15);
        assert_eq!(formal_stats.formal_cached_runs, 1);
        assert!(formal_stats.format_text().contains("formal_coverage:"));
        assert!(formal_stats.to_json().contains("\"formal_models_total\":2"));
        assert_eq!(ingest_timing_jsonl(&dir.join("missing"), "demo").len(), 0);
        assert_eq!(ingest_events_tsv(&dir.join("missing"), "demo").len(), 0);
        assert_eq!(ingest_formal_cache(&dir.join("missing"), "demo").len(), 0);
        let _ = fs::write(state.join("formal-cache.json"), "{bad");
        assert_eq!(
            ingest_formal_cache(&state.join("formal-cache.json"), "demo").len(),
            0
        );
        let _ = fs::write(state.join("formal-cache.json"), "{}");
        assert_eq!(
            ingest_formal_cache(&state.join("formal-cache.json"), "demo").len(),
            0
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn make_gate(
        ts: u64,
        gate: &str,
        dur: f64,
        cache: Option<bool>,
        caught: bool,
    ) -> TelemetryEvent {
        TelemetryEvent {
            version: 1,
            ts,
            payload: TelemetryPayload::GateRun {
                repo: String::from("alpha"),
                branch: String::from("main"),
                gate: String::from(gate),
                tier: String::from("0"),
                status: String::from(if caught { "fail" } else { "pass" }),
                duration_s: dur,
                cache_hit: cache,
                caught_defect: caught,
            },
        }
    }

    fn make_merge(ts: u64, pr: &str, mode: MergeMode, cycle: f64) -> TelemetryEvent {
        TelemetryEvent {
            version: 1,
            ts,
            payload: TelemetryPayload::MergeVerdict {
                repo: String::from("alpha"),
                pr: String::from(pr),
                merge_mode: mode,
                cycle_time_s: cycle,
            },
        }
    }

    #[allow(clippy::too_many_lines)]
    fn sample_metrics_events(now: u64) -> Vec<TelemetryEvent> {
        let mut events = vec![
            make_gate(now - 100, "lint", 2.0, Some(true), true),
            make_gate(now - 90, "lint", 0.0, Some(false), false),
            make_gate(now - 75, "zero-dur-a", 0.0, None, false),
            make_gate(now - 70, "zero-dur-b", 0.0, None, false),
        ];
        for idx in 0..PRUNE_MIN_RUNS {
            events.push(make_gate(now - 80, "slow-zero", 2.4, None, false));
            let _ = idx;
        }
        events.extend(vec![
            TelemetryEvent {
                version: 1,
                ts: now - 60,
                payload: TelemetryPayload::BiteRun {
                    repo: String::from("alpha"),
                    gate: String::from("lint"),
                    bite: String::from("b1"),
                    passed: true,
                    duration_s: 1.0,
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 50,
                payload: TelemetryPayload::GuardDecision {
                    repo: String::from("alpha"),
                    rule: String::from("thresholds"),
                    action: GuardAction::Deny,
                    latency_ms: 3,
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 45,
                payload: TelemetryPayload::BiteRun {
                    repo: String::from("alpha"),
                    gate: String::from("lint"),
                    bite: String::from("failed-bite"),
                    passed: false,
                    duration_s: 0.4,
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 45,
                payload: TelemetryPayload::GuardDecision {
                    repo: String::from("alpha"),
                    rule: String::from("manifest"),
                    action: GuardAction::Deny,
                    latency_ms: 2,
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 40,
                payload: TelemetryPayload::GuardDecision {
                    repo: String::from("alpha"),
                    rule: String::from("thresholds"),
                    action: GuardAction::Deny,
                    latency_ms: 2,
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 35,
                payload: TelemetryPayload::GuardDecision {
                    repo: String::from("alpha"),
                    rule: String::from("bites"),
                    action: GuardAction::Deny,
                    latency_ms: 2,
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 30,
                payload: TelemetryPayload::GuardDecision {
                    repo: String::from("alpha"),
                    rule: String::from("ok"),
                    action: GuardAction::Allow,
                    latency_ms: 1,
                },
            },
            make_merge(now - 20, "10", MergeMode::Agent, 100.0),
            make_merge(now - 15, "11", MergeMode::Agent, 200.0),
            make_merge(now - 10, "12", MergeMode::Owner, 300.0),
            make_merge(now - 5, "13", MergeMode::Wait, 500.0),
            TelemetryEvent {
                version: 1,
                ts: now - 2,
                payload: TelemetryPayload::FlakeEvent {
                    repo: String::from("alpha"),
                    gate: String::from("test"),
                    test_name: String::from("test_flaky"),
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 1,
                payload: TelemetryPayload::FlakeEvent {
                    repo: String::from("beta"),
                    gate: String::from("test"),
                    test_name: String::from("other"),
                },
            },
            TelemetryEvent {
                version: 1,
                ts: now - 20 * 86_400,
                payload: TelemetryPayload::FlakeEvent {
                    repo: String::from("alpha"),
                    gate: String::from("test"),
                    test_name: String::from("old"),
                },
            },
        ]);
        events
    }

    #[test]
    fn computes_all_seven_metrics_and_prune_candidates() {
        let now = 1_800_000_000_u64;
        let events = sample_metrics_events(now);

        let stats = compute_stats(&events, Some("alpha"), Some(7), now);
        assert_eq!(stats.total_events, 41);
        assert_eq!(stats.gate_runs_total, 29);
        assert_eq!(stats.bite_runs_total, 2);
        assert_eq!(stats.guard_decisions_total, 5);
        assert_eq!(stats.merge_verdicts_total, 4);
        assert_eq!(stats.agent_merges, 2);
        assert_eq!(stats.owner_merges, 1);
        assert_eq!(stats.wait_verdicts, 1);
        assert_eq!(stats.owner_interrupts_total, 5);
        assert!((stats.autonomy_rate.unwrap_or(0.0) - 0.5).abs() < 1e-6);
        assert!((stats.owner_interrupts_per_week - 5.0).abs() < 1e-6);
        assert!((stats.mean_time_to_green_s.unwrap_or(0.0) - 200.0).abs() < 1e-6);
        assert!((stats.cache_hit_ratio.unwrap_or(0.0) - 0.5).abs() < 1e-6);
        assert!((stats.flake_rate.unwrap_or(0.0) - (1.0 / 29.0)).abs() < 1e-6);
        assert_eq!(stats.top_guard_friction.len(), 3);
        assert_eq!(stats.top_guard_friction[0].rule, "thresholds");
        assert_eq!(stats.top_guard_friction[0].count, 2);
        assert_eq!(stats.top_guard_friction[1].rule, "bites");
        assert_eq!(stats.top_guard_friction[2].rule, "manifest");
        assert_eq!(stats.per_gate_efficiency[0].gate, "slow-zero");
        assert!(stats.per_gate_efficiency[0].prune_candidate);
        assert!(!stats.per_gate_efficiency[1].prune_candidate);

        let text = stats.format_text();
        assert!(text.contains("autonomy_rate:"));
        assert!(text.contains("[prune-candidate:"));
        assert!(text.contains("thresholds: 2"));
        let rendered_json = stats.to_json();
        assert!(rendered_json.contains("\"prune_candidate\":true"));
        assert!(rendered_json.contains("\"autonomy_rate\":0.5"));

        let all_window = compute_stats(&events, None, None, now);
        assert!(all_window.owner_interrupts_per_week < 5.0);

        let zero_ts = vec![
            make_gate(0, "zero-ts", 1.0, None, false),
            TelemetryEvent {
                version: 1,
                ts: now,
                payload: TelemetryPayload::BiteRun {
                    repo: String::from("alpha"),
                    gate: String::from("bite-only"),
                    bite: String::from("b2"),
                    passed: true,
                    duration_s: 0.5,
                },
            },
        ];
        let zero_stats = compute_stats(&zero_ts, None, None, now);
        assert_eq!(zero_stats.gate_runs_total, 1);
        assert!(
            zero_stats
                .per_gate_efficiency
                .iter()
                .any(|g| g.gate == "bite-only" && g.bite_catches == 1 && g.runs == 0)
        );

        let empty = compute_stats(&[], None, None, now);
        assert_eq!(empty.total_events, 0);
        assert!(empty.autonomy_rate.is_none());
        assert!(empty.mean_time_to_green_s.is_none());
        assert!(empty.cache_hit_ratio.is_none());
        assert!(empty.flake_rate.is_none());
        let empty_text = empty.format_text();
        assert!(empty_text.contains("top_guard_friction:        none"));
        assert!(empty_text.contains("per_gate_efficiency:       none"));
        assert!(empty.to_json().contains("\"autonomy_rate\":null"));
    }

    #[test]
    fn prune_candidates_require_min_runs_and_exempt_security_invariant_gates()
    -> Result<(), Box<dyn std::error::Error>> {
        let now = 1_800_000_000_u64;
        let mut events = Vec::new();
        for _ in 0..(PRUNE_MIN_RUNS - 1) {
            events.push(make_gate(
                now - 50,
                "under-min-runs",
                3.0,
                Some(false),
                false,
            ));
        }
        for &exempt in &PRUNE_EXEMPT_GATES {
            assert!(is_prune_exempt_gate(exempt));
            for _ in 0..PRUNE_MIN_RUNS {
                events.push(make_gate(now - 40, exempt, 2.0, Some(false), false));
            }
        }
        assert!(!is_prune_exempt_gate("custom-slow"));
        for _ in 0..PRUNE_MIN_RUNS {
            events.push(make_gate(now - 30, "custom-slow", 2.0, Some(true), false));
        }

        let stats = compute_stats(&events, Some("alpha"), Some(7), now);
        for row in &stats.per_gate_efficiency {
            if row.gate == "custom-slow" {
                assert!(row.prune_candidate);
            } else {
                assert!(
                    !row.prune_candidate,
                    "gate {} must not be prune_candidate",
                    row.gate
                );
            }
        }

        let recovery_events = vec![
            make_gate(now - 60, "lint", 1.5, Some(false), true),
            make_gate(now - 40, "lint", 1.0, Some(true), false),
            make_gate(now - 10, "types", 2.0, Some(false), true),
            make_gate(now - 10, "types", 4.0, Some(false), false),
        ];
        let rec_stats = compute_stats(&recovery_events, Some("alpha"), None, now);
        assert!((rec_stats.mean_time_to_green_s.unwrap_or(0.0) - 12.0).abs() < 1e-6);
        assert!((rec_stats.cache_hit_ratio.unwrap_or(0.0) - 0.25).abs() < 1e-6);

        let green_only = vec![
            make_gate(now - 20, "lint", 2.0, Some(true), false),
            make_gate(now - 10, "types", 4.0, Some(false), false),
        ];
        let green_stats = compute_stats(&green_only, Some("alpha"), None, now);
        assert!((green_stats.mean_time_to_green_s.unwrap_or(0.0) - 3.0).abs() < 1e-6);

        let dir = temp_dir("repo-telemetry");
        let ev = make_gate(now, "lint", 1.25, Some(true), false);
        let written = append_repo_telemetry(&dir, &ev)?;
        assert!(written.ends_with(".ratchet/telemetry.jsonl"));
        let ingested = ingest_repo_local(&dir, "alpha");
        assert_eq!(ingested.len(), 1);
        assert_eq!(ingested[0], ev);

        let blocker = dir.join("file-blocker");
        fs::write(&blocker, "x")?;
        assert!(matches!(
            append_repo_telemetry(&blocker, &ev),
            Err(TelemetryError::Io(_))
        ));
        let dir_as_file = dir.join("bad-dest");
        fs::create_dir_all(dir_as_file.join(".ratchet/telemetry.jsonl"))?;
        assert!(matches!(
            append_repo_telemetry(&dir_as_file, &ev),
            Err(TelemetryError::Io(_))
        ));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn ingests_bite_timing_jsonl_and_preserves_stamped_rows_across_since_days() {
        let dir = temp_dir("bite-timing");
        let state = dir.join(".ratchet");
        let _ = fs::create_dir_all(&state);
        let _ = fs::write(
            state.join("bite-timing.jsonl"),
            concat!(
                "{\"kind\":\"fault\",\"gate\":\"lint\",\"bite\":\"b1\",\"seconds\":1.25,\"at\":\"2026-03-10T12:00:00Z\"}\n",
                "{\"key\":\"bite:test/b2\",\"gate\":\"test\",\"bite\":\"b2\",\"duration_s\":2.5,\"status\":\"green\",\"exit\":1,\"ts\":1773144060}\n",
                "{\"key\":\"bite:test/b3\",\"gate\":\"test\",\"bite\":\"b3\",\"seconds\":0.75,\"status\":\"red\",\"exit\":0,\"at\":\"2026-03-10T12:02:00Z\"}\n"
            ),
        );
        let _ = fs::write(
            state.join("timing.jsonl"),
            concat!(
                "{\"key\":\"lint\",\"seconds\":1.5,\"exit\":0,\"at\":\"2026-03-10T12:05:00Z\"}\n",
                "{\"key\":\"unstamped\",\"seconds\":1.0,\"exit\":0}\n"
            ),
        );

        let events = ingest_repo_local(&dir, "demo");
        let bite_durations: Vec<(String, bool, f64)> = events
            .iter()
            .filter_map(|ev| match &ev.payload {
                TelemetryPayload::BiteRun {
                    bite,
                    passed,
                    duration_s,
                    ..
                } => Some((bite.clone(), *passed, *duration_s)),
                _ => None,
            })
            .collect();
        assert_eq!(
            bite_durations,
            vec![
                (String::from("b1"), true, 1.25),
                (String::from("b2"), true, 2.5),
                (String::from("b3"), false, 0.75),
            ]
        );

        let now = parse_timestamp_str("2026-03-12T00:00:00Z").unwrap_or(0);
        let summary = compute_stats(&events, Some("demo"), Some(7), now);
        assert_eq!(summary.bite_runs_total, 3);
        assert_eq!(summary.gate_runs_total, 1);
        assert!(
            summary
                .per_gate_efficiency
                .iter()
                .any(|g| g.gate == "lint" && g.runs == 1 && g.bite_catches == 1)
        );
        assert!(
            summary
                .per_gate_efficiency
                .iter()
                .any(|g| g.gate == "test" && g.bite_catches == 1)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_proc_children_cpu_ticks_and_measures_child_cpu() {
        let sample = "1234 (my (cmd) x) S 1 1234 1234 0 -1 4194304 10 20 0 0 5 3 150 75 20 0 1 0";
        assert_eq!(super::parse_proc_children_cpu_ticks(sample), Some(225));
        assert_eq!(super::parse_proc_children_cpu_ticks("no_paren"), None);
        assert_eq!(super::parse_proc_children_cpu_ticks("1 (a) S 1 2"), None);
        assert_eq!(
            super::parse_proc_children_cpu_ticks("1 (a) S 1 2 3 4 5 6 7 8 9 10 11 12 bad 5 20"),
            None
        );
        assert_eq!(
            super::parse_proc_children_cpu_ticks("1 (a) S 1 2 3 4 5 6 7 8 9 10 11 12 10 bad 20"),
            None
        );

        let dir = temp_dir("cpu-stat");
        assert!(
            (super::read_children_cpu_seconds_at(&dir.join("missing")) - 0.0).abs() < f64::EPSILON
        );
        let mock_stat = dir.join("stat");
        let _ = fs::write(&mock_stat, sample);
        assert!((super::read_children_cpu_seconds_at(&mock_stat) - 2.25).abs() < 1e-6);

        let (code, cpu_s) = super::measure_child_cpu(|| {
            std::process::Command::new("sh")
                .args(["-c", "i=0; while [ $i -lt 25000 ]; do i=$((i+1)); done"])
                .status()
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(1)
        });
        assert_eq!(code, 0);
        assert!(cpu_s >= 0.0);
        #[cfg(target_os = "linux")]
        assert!(cpu_s > 0.0, "expected non-zero child CPU seconds on Linux");
        let _ = fs::remove_dir_all(&dir);
    }
}
