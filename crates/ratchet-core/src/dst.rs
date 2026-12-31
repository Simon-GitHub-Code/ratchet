use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;

use crate::crypto::sha256_hex;
use crate::formal::{ProofVerdict, UnknownReason};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};

pub const DEFAULT_SEED_ENV: &str = "RATCHET_DST_SEED";
pub const DEFAULT_SWARM_MASK_ENV: &str = "RATCHET_DST_SWARM_MASK";
pub const DEFAULT_STEP_LIMIT: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DstError {
    UnknownScenario(String),
    InvalidOption(String),
    Io(String),
}

impl fmt::Display for DstError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownScenario(name) => write!(f, "unknown DST scenario '{name}'"),
            Self::InvalidOption(msg) => write!(f, "invalid DST option: {msg}"),
            Self::Io(msg) => write!(f, "DST I/O error: {msg}"),
        }
    }
}

impl std::error::Error for DstError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        let state = if z == 0 { 0x9e37_79b9_7f4a_7c15 } else { z };
        Self { state }
    }

    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    #[must_use]
    pub fn next_range(&mut self, upper: u64) -> u64 {
        if upper <= 1 {
            return 0;
        }
        self.next_u64() % upper
    }

    #[must_use]
    pub fn next_bool(&mut self, percent_true: u8) -> bool {
        if percent_true == 0 {
            return false;
        }
        if percent_true >= 100 {
            return true;
        }
        self.next_range(100) < u64::from(percent_true)
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        let mut i = items.len();
        while i > 1 {
            i -= 1;
            let idx = usize::try_from(self.next_range((i + 1) as u64)).unwrap_or(0);
            items.swap(i, idx);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwarmMask(pub u64);

impl SwarmMask {
    pub const ALL: Self = Self(u64::MAX);
    pub const NONE: Self = Self(0);

    #[must_use]
    pub fn for_seed(seed: u64) -> Self {
        let mut rng = SeededRng::new(seed ^ 0x5357_4152_4d5f_4d53);
        let density_pct = u8::try_from(15 + rng.next_range(71)).unwrap_or(50);
        let mut bits = 0_u64;
        for bit in 0..64_u32 {
            if rng.next_bool(density_pct) {
                bits |= 1_u64 << bit;
            }
        }
        let tie_bit = u32::try_from(rng.next_range(64)).unwrap_or(0);
        Self::normalize_subset(bits, tie_bit)
    }

    #[must_use]
    pub const fn normalize_subset(bits: u64, tie_bit: u32) -> Self {
        let idx = tie_bit % 64;
        if bits == 0 {
            Self(1_u64 << idx)
        } else if bits == u64::MAX {
            Self(!(1_u64 << idx))
        } else {
            Self(bits)
        }
    }

    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn is_enabled(self, bit: u8) -> bool {
        bit < 64 && ((self.0 >> bit) & 1 == 1)
    }

    #[must_use]
    pub const fn active_count(self) -> u32 {
        self.0.count_ones()
    }

    #[must_use]
    pub const fn masked_count(self) -> u64 {
        64_u64.saturating_sub(self.0.count_ones() as u64)
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        format!("0x{:016x}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayToken {
    pub seed: u64,
    pub swarm_mask: SwarmMask,
    pub step_limit: u64,
}

impl ReplayToken {
    #[must_use]
    pub fn encode(&self) -> String {
        let mut payload = [0_u8; 24];
        payload[..8].copy_from_slice(&self.seed.to_be_bytes());
        payload[8..16].copy_from_slice(&self.swarm_mask.0.to_be_bytes());
        payload[16..24].copy_from_slice(&self.step_limit.to_be_bytes());
        let checksum = &sha256_hex(&payload)[..8];
        let mut out = String::with_capacity(60);
        out.push_str("rt1_");
        for byte in payload {
            let _ = write!(out, "{byte:02x}");
        }
        out.push_str(checksum);
        out
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn decode(raw: &str) -> Result<Self, DstError> {
        let trimmed = raw.trim();
        let Some(hex_body) = trimmed.strip_prefix("rt1_") else {
            return Err(DstError::InvalidOption(format!(
                "replay token '{trimmed}' must start with 'rt1_'"
            )));
        };
        if hex_body.len() != 56 || !hex_body.is_ascii() {
            return Err(DstError::InvalidOption(format!(
                "replay token '{trimmed}' must have 56 ASCII hex digits after 'rt1_'"
            )));
        }
        let mut payload = [0_u8; 24];
        for (idx, slot) in payload.iter_mut().enumerate() {
            let slice = &hex_body[idx * 2..idx * 2 + 2];
            *slot = u8::from_str_radix(slice, 16).map_err(|_| {
                DstError::InvalidOption(format!("invalid hex in replay token '{trimmed}'"))
            })?;
        }
        let expected_sum = &sha256_hex(&payload)[..8];
        let given_sum = &hex_body[48..56];
        if !given_sum.eq_ignore_ascii_case(expected_sum) {
            return Err(DstError::InvalidOption(format!(
                "replay token '{trimmed}' failed checksum verification"
            )));
        }
        let mut s_bytes = [0_u8; 8];
        let mut m_bytes = [0_u8; 8];
        let mut l_bytes = [0_u8; 8];
        s_bytes.copy_from_slice(&payload[..8]);
        m_bytes.copy_from_slice(&payload[8..16]);
        l_bytes.copy_from_slice(&payload[16..24]);
        Ok(Self {
            seed: u64::from_be_bytes(s_bytes),
            swarm_mask: SwarmMask(u64::from_be_bytes(m_bytes)),
            step_limit: u64::from_be_bytes(l_bytes),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReachKind {
    Always,
    Sometimes,
    Reachable,
    Unreachable,
}

impl ReachKind {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, DstError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" => Ok(Self::Always),
            "sometimes" => Ok(Self::Sometimes),
            "reachable" => Ok(Self::Reachable),
            "unreachable" => Ok(Self::Unreachable),
            other => Err(DstError::InvalidOption(format!(
                "unknown reach kind '{other}' (expected always|sometimes|reachable|unreachable)"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Sometimes => "sometimes",
            Self::Reachable => "reachable",
            Self::Unreachable => "unreachable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachSiteSpec {
    pub kind: ReachKind,
    pub name: String,
}

impl ReachSiteSpec {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, DstError> {
        let Some((kind_raw, name_raw)) = raw.trim().split_once(':') else {
            return Err(DstError::InvalidOption(format!(
                "reach site '{raw}' must be '<kind>:<name>'"
            )));
        };
        let kind = ReachKind::parse(kind_raw)?;
        let name = name_raw.trim();
        if name.is_empty() {
            return Err(DstError::InvalidOption(format!(
                "reach site '{raw}' has empty site name"
            )));
        }
        Ok(Self {
            kind,
            name: name.to_owned(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReachSiteStats {
    pub total_hits: u64,
    pub seeds_hit: u64,
    pub explicit_misses: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReachTracker {
    expected: BTreeMap<String, ReachKind>,
    observed: BTreeMap<String, ReachSiteStats>,
}

impl ReachTracker {
    #[must_use]
    pub fn new(specs: &[ReachSiteSpec]) -> Self {
        let mut expected = BTreeMap::new();
        let mut observed = BTreeMap::new();
        for spec in specs {
            expected.insert(spec.name.clone(), spec.kind);
            observed.insert(spec.name.clone(), ReachSiteStats::default());
        }
        Self { expected, observed }
    }

    pub fn ingest_seed_output(&mut self, output: &str) {
        let mut per_seed_hits: BTreeMap<String, u64> = BTreeMap::new();
        let mut per_seed_misses: BTreeMap<String, u64> = BTreeMap::new();
        for raw_line in output.lines() {
            let line = raw_line.trim();
            if let Some(rest) = line.strip_prefix("RATCHET_REACH:") {
                if let Some((site_raw, val_raw)) = rest.rsplit_once(':') {
                    let site = site_raw.trim();
                    if !site.is_empty()
                        && let Some((hits, misses)) = parse_reach_value(val_raw.trim())
                    {
                        *per_seed_hits.entry(site.to_owned()).or_insert(0) += hits;
                        *per_seed_misses.entry(site.to_owned()).or_insert(0) += misses;
                    }
                }
            } else if line.starts_with('{')
                && let Ok(json) = parse_json(line)
            {
                ingest_reach_json(&json, &mut per_seed_hits, &mut per_seed_misses);
            }
        }
        let all_sites: BTreeSet<String> = per_seed_hits
            .keys()
            .chain(per_seed_misses.keys())
            .cloned()
            .collect();
        for site in all_sites {
            let hits = per_seed_hits.get(&site).copied().unwrap_or(0);
            let misses = per_seed_misses.get(&site).copied().unwrap_or(0);
            let stats = self.observed.entry(site).or_default();
            stats.total_hits = stats.total_hits.saturating_add(hits);
            stats.explicit_misses = stats.explicit_misses.saturating_add(misses);
            if hits > 0 {
                stats.seeds_hit = stats.seeds_hit.saturating_add(1);
            }
        }
    }

    #[must_use]
    pub fn observed(&self) -> &BTreeMap<String, ReachSiteStats> {
        &self.observed
    }

    #[must_use]
    pub fn evaluate(&self, accepted_seeds: u64) -> Option<(String, String)> {
        for (site, kind) in &self.expected {
            let stats = self.observed.get(site).cloned().unwrap_or_default();
            match kind {
                ReachKind::Always => {
                    if stats.seeds_hit < accepted_seeds || stats.explicit_misses > 0 {
                        return Some((
                            format!("reach:always:{site}"),
                            format!(
                                "always-site '{site}' hit on {}/{accepted_seeds} seed(s) with {} explicit miss(es)",
                                stats.seeds_hit, stats.explicit_misses
                            ),
                        ));
                    }
                }
                ReachKind::Sometimes => {
                    if stats.total_hits == 0 {
                        return Some((
                            format!("reach:sometimes:{site}"),
                            format!(
                                "sometimes-site '{site}' was never hit across {accepted_seeds} seed(s)"
                            ),
                        ));
                    }
                }
                ReachKind::Reachable => {
                    if stats.total_hits == 0 {
                        return Some((
                            format!("reach:reachable:{site}"),
                            format!(
                                "reachable-site '{site}' was never hit across {accepted_seeds} seed(s)"
                            ),
                        ));
                    }
                }
                ReachKind::Unreachable => {
                    if stats.total_hits > 0 {
                        return Some((
                            format!("reach:unreachable:{site}"),
                            format!(
                                "unreachable-site '{site}' was hit {} time(s)",
                                stats.total_hits
                            ),
                        ));
                    }
                }
            }
        }
        None
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let entries = self
            .observed
            .iter()
            .map(|(site, stats)| {
                let kind_val = self.expected.get(site).map_or(JsonValue::Null, |k| {
                    JsonValue::Str(String::from(k.as_str()))
                });
                (
                    site.clone(),
                    JsonValue::Object(vec![
                        (String::from("kind"), kind_val),
                        (String::from("total_hits"), JsonValue::U64(stats.total_hits)),
                        (String::from("seeds_hit"), JsonValue::U64(stats.seeds_hit)),
                        (
                            String::from("explicit_misses"),
                            JsonValue::U64(stats.explicit_misses),
                        ),
                    ]),
                )
            })
            .collect();
        JsonValue::Object(entries)
    }
}

fn parse_reach_value(raw: &str) -> Option<(u64, u64)> {
    if raw.eq_ignore_ascii_case("true") {
        Some((1, 0))
    } else if raw.eq_ignore_ascii_case("false") {
        Some((0, 1))
    } else if let Ok(n) = raw.parse::<u64>() {
        if n > 0 { Some((n, 0)) } else { Some((0, 1)) }
    } else {
        None
    }
}

fn ingest_reach_json(
    json: &JsonValue,
    per_seed_hits: &mut BTreeMap<String, u64>,
    per_seed_misses: &mut BTreeMap<String, u64>,
) {
    let Some(reach_obj) = json
        .get("ratchet_reach")
        .or_else(|| json.get("reach"))
        .and_then(JsonValue::as_object)
    else {
        return;
    };
    for (site, val) in reach_obj {
        let parsed = match val {
            JsonValue::Bool(true) => Some((1, 0)),
            JsonValue::Bool(false) => Some((0, 1)),
            JsonValue::U64(n) => Some(if *n > 0 { (*n, 0) } else { (0, 1) }),
            _ => None,
        };
        if let Some((h, m)) = parsed {
            *per_seed_hits.entry(site.clone()).or_insert(0) += h;
            *per_seed_misses.entry(site.clone()).or_insert(0) += m;
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_seed_spec(raw: &str) -> Result<Vec<u64>, DstError> {
    let trimmed = raw.trim();
    if let Some((start_s, end_s)) = trimmed.split_once("..=") {
        let start = start_s
            .trim()
            .parse::<u64>()
            .map_err(|_| DstError::InvalidOption(format!("invalid seed range '{trimmed}'")))?;
        let end = end_s
            .trim()
            .parse::<u64>()
            .map_err(|_| DstError::InvalidOption(format!("invalid seed range '{trimmed}'")))?;
        return Ok(if start <= end {
            (start..=end).collect()
        } else {
            Vec::new()
        });
    }
    if let Some((start_s, end_s)) = trimmed.split_once("..") {
        let start = start_s
            .trim()
            .parse::<u64>()
            .map_err(|_| DstError::InvalidOption(format!("invalid seed range '{trimmed}'")))?;
        let end = end_s
            .trim()
            .parse::<u64>()
            .map_err(|_| DstError::InvalidOption(format!("invalid seed range '{trimmed}'")))?;
        return Ok(if start < end {
            (start..end).collect()
        } else {
            Vec::new()
        });
    }
    let count = trimmed
        .parse::<u64>()
        .map_err(|_| DstError::InvalidOption(format!("invalid --seeds '{trimmed}'")))?;
    Ok(if count == 0 {
        Vec::new()
    } else {
        (1..=count).collect()
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoDstConfig {
    pub command: Option<String>,
    pub seeds: Option<String>,
    pub seed_env: Option<String>,
    pub swarm_mask_env: Option<String>,
    pub step_limit: Option<u64>,
    pub reach_sites: Vec<ReachSiteSpec>,
    pub require_diversity: bool,
}

#[allow(clippy::missing_errors_doc)]
pub fn load_repo_dst_config(root: &Path) -> Result<Option<RepoDstConfig>, DstError> {
    let cfg_path = root.join("ratchet.toml");
    if !cfg_path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&cfg_path).map_err(|e| DstError::Io(e.to_string()))?;
    let parsed = parse_toml(&text)
        .map_err(|e| DstError::InvalidOption(format!("ratchet.toml parse error: {e}")))?;
    let Some(dst_tbl) = parsed.get("dst").and_then(TomlValue::as_table) else {
        return Ok(None);
    };
    let command = dst_tbl
        .get("command")
        .or_else(|| dst_tbl.get("cmd"))
        .and_then(TomlValue::as_str)
        .map(str::to_owned);
    let seeds = match dst_tbl.get("seeds") {
        Some(TomlValue::Int(n)) => Some(n.to_string()),
        Some(TomlValue::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let seed_env = dst_tbl
        .get("seed_env")
        .and_then(TomlValue::as_str)
        .map(str::to_owned);
    let swarm_mask_env = dst_tbl
        .get("swarm_mask_env")
        .and_then(TomlValue::as_str)
        .map(str::to_owned);
    let step_limit = dst_tbl
        .get("step_limit")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok());
    let mut reach_sites = Vec::new();
    if let Some(arr) = dst_tbl.get("reach_sites").and_then(TomlValue::as_array) {
        for item in arr {
            let Some(raw) = item.as_str() else {
                return Err(DstError::InvalidOption(String::from(
                    "[dst].reach_sites entries must be strings",
                )));
            };
            reach_sites.push(ReachSiteSpec::parse(raw)?);
        }
    }
    let require_diversity = dst_tbl
        .get("require_diversity")
        .and_then(TomlValue::as_bool)
        .unwrap_or(false);
    Ok(Some(RepoDstConfig {
        command,
        seeds,
        seed_env,
        swarm_mask_env,
        step_limit,
        reach_sites,
        require_diversity,
    }))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetDstOptions {
    pub command: Option<String>,
    pub seeds_spec: Option<String>,
    pub exact_seed: Option<u64>,
    pub seed_env: Option<String>,
    pub swarm_mask_env: Option<String>,
    pub step_limit: Option<u64>,
    pub reach_sites: Vec<ReachSiteSpec>,
    pub replay: Option<String>,
    pub require_diversity: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetDstReport {
    pub passed: bool,
    pub command: String,
    pub seeds_run: u64,
    pub accepted_trials: u64,
    pub rejected_trials: u64,
    pub distinct_traces: usize,
    pub failing_seed: Option<u64>,
    pub failing_swarm_mask: Option<SwarmMask>,
    pub replay_token: Option<String>,
    pub verdict: ProofVerdict,
    pub reach: ReachTracker,
    pub detail: String,
}

impl TargetDstReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("command"),
                JsonValue::Str(self.command.clone()),
            ),
            (String::from("seeds_run"), JsonValue::U64(self.seeds_run)),
            (
                String::from("accepted_trials"),
                JsonValue::U64(self.accepted_trials),
            ),
            (
                String::from("rejected_trials"),
                JsonValue::U64(self.rejected_trials),
            ),
            (
                String::from("distinct_traces"),
                JsonValue::U64(self.distinct_traces as u64),
            ),
            (
                String::from("failing_seed"),
                self.failing_seed.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (
                String::from("failing_swarm_mask"),
                self.failing_swarm_mask
                    .map_or(JsonValue::Null, |m| JsonValue::Str(m.to_hex())),
            ),
            (
                String::from("replay_token"),
                self.replay_token
                    .as_ref()
                    .map_or(JsonValue::Null, |t| JsonValue::Str(t.clone())),
            ),
            (String::from("verdict"), self.verdict.to_json_value()),
            (String::from("reach"), self.reach.to_json_value()),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet dst: {status} (verdict={}, seeds={}, accepted={}, rejected={})",
            self.verdict.status_str(),
            self.seeds_run,
            self.accepted_trials,
            self.rejected_trials
        );
        let _ = writeln!(out, "  detail: {}", self.detail);
        if let Some(tok) = &self.replay_token {
            let _ = writeln!(out, "  replay: ratchet formal dst --replay {tok}");
        }
        out
    }
}

fn validate_env_name(name: &str) -> Result<&str, DstError> {
    let trimmed = name.trim();
    let valid = !trimmed.is_empty()
        && trimmed
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()));
    if valid {
        Ok(trimmed)
    } else {
        Err(DstError::InvalidOption(format!(
            "invalid environment variable name '{name}'"
        )))
    }
}

fn build_seed_plan(
    opts: &TargetDstOptions,
    repo_cfg: Option<&RepoDstConfig>,
) -> Result<(Vec<(u64, SwarmMask)>, u64), DstError> {
    let default_limit = opts
        .step_limit
        .or_else(|| repo_cfg.and_then(|c| c.step_limit))
        .unwrap_or(DEFAULT_STEP_LIMIT);
    if let Some(raw_tok) = &opts.replay {
        let decoded = ReplayToken::decode(raw_tok)?;
        let limit = opts.step_limit.unwrap_or(decoded.step_limit);
        return Ok((vec![(decoded.seed, decoded.swarm_mask)], limit));
    }
    if let Some(seed) = opts.exact_seed {
        return Ok((vec![(seed, SwarmMask::for_seed(seed))], default_limit));
    }
    let spec_raw = opts
        .seeds_spec
        .as_deref()
        .or_else(|| repo_cfg.and_then(|c| c.seeds.as_deref()))
        .unwrap_or("16");
    let seeds = parse_seed_spec(spec_raw)?;
    let pairs = seeds
        .into_iter()
        .map(|s| (s, SwarmMask::for_seed(s)))
        .collect();
    Ok((pairs, default_limit))
}

fn unknown_dst_report(
    command: String,
    reach: ReachTracker,
    reason: UnknownReason,
    detail: String,
    seeds_run: u64,
    rejected_trials: u64,
) -> TargetDstReport {
    TargetDstReport {
        passed: false,
        command,
        seeds_run,
        accepted_trials: 0,
        rejected_trials,
        distinct_traces: 0,
        failing_seed: None,
        failing_swarm_mask: None,
        replay_token: None,
        verdict: ProofVerdict::Unknown {
            reason,
            detail: detail.clone(),
        },
        reach,
        detail,
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn run_target_dst_campaign(
    root: &Path,
    opts: &TargetDstOptions,
    executor: &dyn CommandExecutor,
) -> Result<TargetDstReport, DstError> {
    let repo_cfg = load_repo_dst_config(root)?;
    let command = opts
        .command
        .clone()
        .or_else(|| repo_cfg.as_ref().and_then(|c| c.command.clone()))
        .unwrap_or_default();
    let seed_env = validate_env_name(
        opts.seed_env
            .as_deref()
            .or_else(|| repo_cfg.as_ref().and_then(|c| c.seed_env.as_deref()))
            .unwrap_or(DEFAULT_SEED_ENV),
    )?;
    let mask_env = validate_env_name(
        opts.swarm_mask_env
            .as_deref()
            .or_else(|| repo_cfg.as_ref().and_then(|c| c.swarm_mask_env.as_deref()))
            .unwrap_or(DEFAULT_SWARM_MASK_ENV),
    )?;
    let mut reach_specs = repo_cfg
        .as_ref()
        .map_or_else(Vec::new, |c| c.reach_sites.clone());
    reach_specs.extend(opts.reach_sites.iter().cloned());
    let mut reach = ReachTracker::new(&reach_specs);
    let require_diversity =
        opts.require_diversity || repo_cfg.as_ref().is_some_and(|c| c.require_diversity);

    if command.trim().is_empty() {
        return Ok(unknown_dst_report(
            command,
            reach,
            UnknownReason::NoTrials,
            String::from(
                "no DST simulation command configured (set [dst].command in ratchet.toml, pass --cmd, or pass --builtin-demo)",
            ),
            0,
            0,
        ));
    }
    let (seed_plan, step_limit) = build_seed_plan(opts, repo_cfg.as_ref())?;
    if seed_plan.is_empty() {
        return Ok(unknown_dst_report(
            command,
            reach,
            UnknownReason::NoTrials,
            String::from("DST campaign executed 0 seeds"),
            0,
            0,
        ));
    }
    Ok(execute_dst_seed_plan(
        root,
        &command,
        seed_env,
        mask_env,
        step_limit,
        require_diversity,
        &seed_plan,
        &mut reach,
        executor,
    ))
}

#[allow(clippy::too_many_arguments)]
fn execute_dst_seed_plan(
    root: &Path,
    command: &str,
    seed_env: &str,
    mask_env: &str,
    step_limit: u64,
    require_diversity: bool,
    seed_plan: &[(u64, SwarmMask)],
    reach: &mut ReachTracker,
    executor: &dyn CommandExecutor,
) -> TargetDstReport {
    let mut seeds_run = 0_u64;
    let mut accepted = 0_u64;
    let mut rejected = 0_u64;
    let mut total_masked_bits = 0_u64;
    let mut trace_hashes = BTreeSet::new();
    let mut last_token = String::new();

    for &(seed, mask) in seed_plan {
        seeds_run += 1;
        let token = ReplayToken {
            seed,
            swarm_mask: mask,
            step_limit,
        }
        .encode();
        let shell_cmd = format!(
            "export {seed_env}='{seed}' {mask_env}='{}' {mask_env}_HEX='{}' RATCHET_DST_STEP_LIMIT='{step_limit}' RATCHET_DST_REPLAY='{token}'; {command}",
            mask.bits(),
            mask.to_hex()
        );
        let out = executor.run_shell(&shell_cmd, root);
        let combined = format!("{}\n{}", out.stdout, out.stderr);
        if out.exit_code != 0 {
            reach.ingest_seed_output(&combined);
            let detail = format!(
                "simulation failed on seed {seed} (mask={}, exit={}): {}",
                mask.to_hex(),
                out.exit_code,
                first_non_empty_line(&combined)
            );
            return TargetDstReport {
                passed: false,
                command: command.to_owned(),
                seeds_run,
                accepted_trials: accepted,
                rejected_trials: rejected,
                distinct_traces: trace_hashes.len(),
                failing_seed: Some(seed),
                failing_swarm_mask: Some(mask),
                replay_token: Some(token.clone()),
                verdict: ProofVerdict::Violated {
                    invariant: String::from("simulation_exit"),
                    detail: detail.clone(),
                    witness: token,
                },
                reach: reach.clone(),
                detail,
            };
        }
        if combined
            .lines()
            .any(|l| l.trim().eq_ignore_ascii_case("RATCHET_DST_TRIAL:rejected"))
        {
            rejected += 1;
        } else {
            accepted += 1;
            total_masked_bits = total_masked_bits.saturating_add(mask.masked_count());
            reach.ingest_seed_output(&combined);
            trace_hashes.insert(sha256_hex(combined.as_bytes()));
        }
        last_token = token;
    }

    finalize_dst_campaign(
        command,
        seeds_run,
        accepted,
        rejected,
        total_masked_bits,
        require_diversity,
        &trace_hashes,
        &last_token,
        reach,
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_dst_campaign(
    command: &str,
    seeds_run: u64,
    accepted: u64,
    rejected: u64,
    total_masked_bits: u64,
    require_diversity: bool,
    trace_hashes: &BTreeSet<String>,
    last_token: &str,
    reach: &ReachTracker,
) -> TargetDstReport {
    if accepted == 0 {
        return unknown_dst_report(
            command.to_owned(),
            reach.clone(),
            UnknownReason::AllRejected,
            format!("all {rejected} simulation trial(s) were rejected"),
            seeds_run,
            rejected,
        );
    }
    if let Some((inv, msg)) = reach.evaluate(accepted) {
        return TargetDstReport {
            passed: false,
            command: command.to_owned(),
            seeds_run,
            accepted_trials: accepted,
            rejected_trials: rejected,
            distinct_traces: trace_hashes.len(),
            failing_seed: None,
            failing_swarm_mask: None,
            replay_token: (!last_token.is_empty()).then(|| last_token.to_owned()),
            verdict: ProofVerdict::Violated {
                invariant: inv,
                detail: msg.clone(),
                witness: last_token.to_owned(),
            },
            reach: reach.clone(),
            detail: msg,
        };
    }
    if require_diversity && accepted >= 2 && trace_hashes.len() <= 1 {
        return TargetDstReport {
            passed: false,
            command: command.to_owned(),
            seeds_run,
            accepted_trials: accepted,
            rejected_trials: rejected,
            distinct_traces: trace_hashes.len(),
            failing_seed: None,
            failing_swarm_mask: None,
            replay_token: None,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::DriftedReplay,
                detail: String::from(
                    "simulation emitted identical output across all seeds and swarm masks",
                ),
            },
            reach: reach.clone(),
            detail: String::from(
                "simulation emitted identical output across all seeds and swarm masks",
            ),
        };
    }
    let detail = format!(
        "sampled {accepted} accepted seed(s) ({rejected} rejected, {} distinct trace(s))",
        trace_hashes.len()
    );
    TargetDstReport {
        passed: true,
        command: command.to_owned(),
        seeds_run,
        accepted_trials: accepted,
        rejected_trials: rejected,
        distinct_traces: trace_hashes.len(),
        failing_seed: None,
        failing_swarm_mask: None,
        replay_token: None,
        verdict: ProofVerdict::Sampled {
            accepted,
            rejected,
            masked_bits: total_masked_bits,
        },
        reach: reach.clone(),
        detail,
    }
}

fn first_non_empty_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("non-zero exit")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualTimer {
    pub id: u64,
    pub label: String,
    pub deadline_mono_ms: u64,
    pub deadline_wall_ms: i64,
    pub fired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualClock {
    monotonic_ms: u64,
    wall_ms: i64,
    next_timer_id: u64,
    timers: Vec<VirtualTimer>,
}

impl VirtualClock {
    #[must_use]
    pub const fn new(initial_wall_ms: i64) -> Self {
        Self {
            monotonic_ms: 0,
            wall_ms: initial_wall_ms,
            next_timer_id: 1,
            timers: Vec::new(),
        }
    }

    #[must_use]
    pub const fn monotonic_ms(&self) -> u64 {
        self.monotonic_ms
    }

    #[must_use]
    pub const fn wall_ms(&self) -> i64 {
        self.wall_ms
    }

    pub fn tick(&mut self, delta_ms: u64) {
        self.monotonic_ms = self.monotonic_ms.saturating_add(delta_ms);
        let delta_i64 = i64::try_from(delta_ms).unwrap_or(i64::MAX);
        self.wall_ms = self.wall_ms.saturating_add(delta_i64);
    }

    pub fn jump_wall(&mut self, delta_ms: i64) {
        self.wall_ms = self.wall_ms.saturating_add(delta_ms);
    }

    pub fn schedule_timer(&mut self, label: &str, delay_ms: u64) -> u64 {
        let id = self.next_timer_id;
        self.next_timer_id += 1;
        let delay_i64 = i64::try_from(delay_ms).unwrap_or(i64::MAX);
        self.timers.push(VirtualTimer {
            id,
            label: label.to_owned(),
            deadline_mono_ms: self.monotonic_ms.saturating_add(delay_ms),
            deadline_wall_ms: self.wall_ms.saturating_add(delay_i64),
            fired: false,
        });
        id
    }

    pub fn pop_expired_monotonic(&mut self) -> Vec<VirtualTimer> {
        let now = self.monotonic_ms;
        let mut fired = Vec::new();
        for timer in &mut self.timers {
            if !timer.fired && timer.deadline_mono_ms <= now {
                timer.fired = true;
                fired.push(timer.clone());
            }
        }
        fired
    }

    pub fn pop_expired_wall(&mut self) -> Vec<VirtualTimer> {
        let now = self.wall_ms;
        let mut fired = Vec::new();
        for timer in &mut self.timers {
            if !timer.fired && timer.deadline_wall_ms <= now {
                timer.fired = true;
                fired.push(timer.clone());
            }
        }
        fired
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub from: String,
    pub to: String,
    pub payload: String,
    pub deliver_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeState {
    pub alive: bool,
    pub durable: BTreeMap<String, String>,
    pub volatile: BTreeMap<String, String>,
}

impl NodeState {
    fn new() -> Self {
        Self {
            alive: true,
            durable: BTreeMap::new(),
            volatile: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultConfig {
    pub reorder_pct: u8,
    pub duplicate_pct: u8,
    pub drop_pct: u8,
    pub max_delay_ms: u64,
}

impl Default for FaultConfig {
    fn default() -> Self {
        Self {
            reorder_pct: 35,
            duplicate_pct: 20,
            drop_pct: 10,
            max_delay_ms: 40,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceStep {
    pub step: usize,
    pub action: String,
    pub state: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultScheduler {
    pub rng: SeededRng,
    pub clock: VirtualClock,
    pub config: FaultConfig,
    pub nodes: BTreeMap<String, NodeState>,
    pub in_flight: Vec<Packet>,
    partition_a: BTreeSet<String>,
    partition_b: BTreeSet<String>,
    pub trace: Vec<TraceStep>,
}

impl FaultScheduler {
    #[must_use]
    pub fn new(seed: u64, initial_wall_ms: i64, config: FaultConfig, node_names: &[&str]) -> Self {
        let mut nodes = BTreeMap::new();
        for name in node_names {
            nodes.insert((*name).to_owned(), NodeState::new());
        }
        Self {
            rng: SeededRng::new(seed),
            clock: VirtualClock::new(initial_wall_ms),
            config,
            nodes,
            in_flight: Vec::new(),
            partition_a: BTreeSet::new(),
            partition_b: BTreeSet::new(),
            trace: Vec::new(),
        }
    }

    pub fn record(&mut self, action: &str, state: BTreeMap<String, String>) {
        let step = self.trace.len();
        self.trace.push(TraceStep {
            step,
            action: action.to_owned(),
            state,
        });
    }

    pub fn set_partition(&mut self, group_a: &[&str], group_b: &[&str]) {
        self.partition_a = group_a.iter().map(|s| (*s).to_owned()).collect();
        self.partition_b = group_b.iter().map(|s| (*s).to_owned()).collect();
    }

    pub fn heal_partition(&mut self) {
        self.partition_a.clear();
        self.partition_b.clear();
    }

    #[must_use]
    pub fn is_partitioned(&self, from: &str, to: &str) -> bool {
        (self.partition_a.contains(from) && self.partition_b.contains(to))
            || (self.partition_b.contains(from) && self.partition_a.contains(to))
    }

    pub fn send(&mut self, from: &str, to: &str, payload: &str) {
        if self.is_partitioned(from, to) || self.rng.next_bool(self.config.drop_pct) {
            return;
        }
        let delay = 1 + self.rng.next_range(self.config.max_delay_ms.max(1));
        let pkt = Packet {
            from: from.to_owned(),
            to: to.to_owned(),
            payload: payload.to_owned(),
            deliver_at_ms: self.clock.monotonic_ms().saturating_add(delay),
        };
        self.in_flight.push(pkt.clone());
        if self.rng.next_bool(self.config.duplicate_pct) {
            let dup_delay = 1 + self.rng.next_range(self.config.max_delay_ms.max(1));
            self.in_flight.push(Packet {
                deliver_at_ms: self.clock.monotonic_ms().saturating_add(dup_delay),
                ..pkt
            });
        }
        if self.in_flight.len() > 1 && self.rng.next_bool(self.config.reorder_pct) {
            let last = self.in_flight.len() - 1;
            let swap_idx = usize::try_from(self.rng.next_range(last as u64)).unwrap_or(0);
            self.in_flight.swap(last, swap_idx);
        }
    }

    pub fn deliver_ready(&mut self) -> Vec<Packet> {
        let now = self.clock.monotonic_ms();
        let mut ready = Vec::new();
        let mut remaining = Vec::new();
        let queued = std::mem::take(&mut self.in_flight);
        for pkt in queued {
            if pkt.deliver_at_ms <= now {
                let alive = self.nodes.get(&pkt.to).is_some_and(|n| n.alive);
                if alive && !self.is_partitioned(&pkt.from, &pkt.to) {
                    ready.push(pkt);
                }
            } else {
                remaining.push(pkt);
            }
        }
        self.in_flight = remaining;
        if ready.len() > 1 && self.rng.next_bool(self.config.reorder_pct) {
            self.rng.shuffle(&mut ready);
        }
        ready
    }

    pub fn crash_node(&mut self, node: &str) {
        if let Some(state) = self.nodes.get_mut(node) {
            state.alive = false;
            state.volatile.clear();
        }
    }

    pub fn restart_node(&mut self, node: &str) {
        if let Some(state) = self.nodes.get_mut(node) {
            state.alive = true;
            state.volatile = state.durable.clone();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DstScenario {
    ClockSkewBug,
    SimulatedPartitionSplit,
}

impl DstScenario {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClockSkewBug => "clock-skew-bug",
            Self::SimulatedPartitionSplit => "simulated-partition-split",
        }
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn parse_selection(raw: &str) -> Result<Vec<Self>, DstError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(vec![Self::ClockSkewBug, Self::SimulatedPartitionSplit]),
            "clock-skew-bug" => Ok(vec![Self::ClockSkewBug]),
            "simulated-partition-split" => Ok(vec![Self::SimulatedPartitionSplit]),
            other => Err(DstError::UnknownScenario(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioOutcome {
    pub scenario: String,
    pub passed: bool,
    pub seeds_run: u64,
    pub failing_seed: Option<u64>,
    pub violated_invariant: Option<String>,
    pub detail: String,
    pub trace: Vec<TraceStep>,
}

impl ScenarioOutcome {
    #[must_use]
    pub fn trace_json(&self) -> String {
        let steps: Vec<JsonValue> = self
            .trace
            .iter()
            .map(|step| {
                let state_fields = step
                    .state
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
                    .collect();
                JsonValue::Object(vec![
                    (String::from("step"), JsonValue::U64(step.step as u64)),
                    (String::from("action"), JsonValue::Str(step.action.clone())),
                    (String::from("state"), JsonValue::Object(state_fields)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("model"), JsonValue::Str(self.scenario.clone())),
            (
                String::from("invariant"),
                self.violated_invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("seed"),
                self.failing_seed.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (String::from("steps"), JsonValue::Array(steps)),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DstReport {
    pub passed: bool,
    pub total_seeds: u64,
    pub verdict: ProofVerdict,
    pub outcomes: Vec<ScenarioOutcome>,
}

impl DstReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let rows: Vec<JsonValue> = self
            .outcomes
            .iter()
            .map(|o| {
                JsonValue::Object(vec![
                    (String::from("scenario"), JsonValue::Str(o.scenario.clone())),
                    (String::from("passed"), JsonValue::Bool(o.passed)),
                    (String::from("seeds_run"), JsonValue::U64(o.seeds_run)),
                    (
                        String::from("failing_seed"),
                        o.failing_seed.map_or(JsonValue::Null, JsonValue::U64),
                    ),
                    (
                        String::from("violated_invariant"),
                        o.violated_invariant
                            .as_ref()
                            .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
                    ),
                    (String::from("detail"), JsonValue::Str(o.detail.clone())),
                    (
                        String::from("trace_steps"),
                        JsonValue::U64(o.trace.len() as u64),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("total_seeds"),
                JsonValue::U64(self.total_seeds),
            ),
            (String::from("verdict"), self.verdict.to_json_value()),
            (String::from("outcomes"), JsonValue::Array(rows)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet dst: {status} (scenarios={}, total_seeds={})",
            self.outcomes.len(),
            self.total_seeds
        );
        for outcome in &self.outcomes {
            let tag = if outcome.passed { "PASS" } else { "FAIL" };
            let _ = writeln!(
                out,
                "  [{tag}] {}: {} (seeds={})",
                outcome.scenario, outcome.detail, outcome.seeds_run
            );
            if let Some(seed) = outcome.failing_seed {
                let tok = ReplayToken {
                    seed,
                    swarm_mask: SwarmMask::for_seed(seed),
                    step_limit: DEFAULT_STEP_LIMIT,
                }
                .encode();
                let _ = writeln!(
                    out,
                    "    SEED={seed} token={tok} replay: ratchet formal dst --scenario {} --seed {seed}",
                    outcome.scenario
                );
            }
        }
        out
    }
}

fn state_map(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn run_clock_skew_seed(seed: u64, inject_bug: bool) -> (bool, String, Vec<TraceStep>) {
    let mut sched = FaultScheduler::new(
        seed,
        1_700_000_000_000,
        FaultConfig::default(),
        &["node-a", "node-b"],
    );
    let lease_ttl_ms = 1_000_u64;
    let lease_mono_expiry = sched.clock.monotonic_ms() + lease_ttl_ms;
    let lease_wall_expiry = sched.clock.wall_ms() + i64::try_from(lease_ttl_ms).unwrap_or(1_000);
    let _timer_id = sched.clock.schedule_timer("lease_a", lease_ttl_ms);

    let mut primary_holder_active = true;
    let mut secondary_holder_active = false;

    sched.record(
        "acquire_lease_a",
        state_map(&[
            ("mono_ms", sched.clock.monotonic_ms().to_string()),
            ("wall_ms", sched.clock.wall_ms().to_string()),
            ("holder_a", String::from("true")),
            ("holder_b", String::from("false")),
        ]),
    );

    for step_idx in 0..8_u64 {
        let tick = 50 + sched.rng.next_range(120);
        sched.clock.tick(tick);
        let jump_forward = step_idx == 2 || sched.rng.next_bool(50);
        let jump_mag = i64::try_from(1_500 + sched.rng.next_range(2_000)).unwrap_or(1_500);
        let jump = if jump_forward { jump_mag } else { -jump_mag };
        sched.clock.jump_wall(jump);

        let mono_expired = sched.clock.monotonic_ms() >= lease_mono_expiry;
        let wall_expired = sched.clock.wall_ms() >= lease_wall_expiry;
        let service_sees_expired = if inject_bug {
            wall_expired
        } else {
            mono_expired
        };

        if mono_expired {
            primary_holder_active = false;
        }
        if service_sees_expired && !secondary_holder_active {
            secondary_holder_active = true;
        }

        sched.record(
            if jump > 0 {
                "clock_jump_forward"
            } else {
                "clock_jump_backward"
            },
            state_map(&[
                ("mono_ms", sched.clock.monotonic_ms().to_string()),
                ("wall_ms", sched.clock.wall_ms().to_string()),
                ("holder_a", primary_holder_active.to_string()),
                ("holder_b", secondary_holder_active.to_string()),
            ]),
        );

        if primary_holder_active && secondary_holder_active {
            return (
                false,
                format!(
                    "dual active lease after wall-clock jump of {jump}ms at mono={}ms",
                    sched.clock.monotonic_ms()
                ),
                sched.trace,
            );
        }
    }

    (
        true,
        String::from("monotonic lease expiry held under forward and backward clock jumps"),
        sched.trace,
    )
}

fn run_partition_split_seed(seed: u64, inject_bug: bool) -> (bool, String, Vec<TraceStep>) {
    let mut sched = FaultScheduler::new(
        seed,
        1_700_000_000_000,
        FaultConfig::default(),
        &["n1", "n2", "n3"],
    );
    let n1 = sched
        .nodes
        .entry(String::from("n1"))
        .or_insert_with(NodeState::new);
    n1.durable.insert(String::from("term"), String::from("1"));
    n1.volatile.insert(String::from("term"), String::from("1"));

    let mut term_a = 1_u64;
    let term_b = 2_u64;

    sched.record(
        "elect_initial_leader_n1",
        state_map(&[
            ("partition", String::from("none")),
            ("leader_a", String::from("n1")),
            ("leader_b", String::from("none")),
            ("committed_a", String::from("false")),
            ("committed_b", String::from("false")),
        ]),
    );

    sched.set_partition(&["n1"], &["n2", "n3"]);
    sched.send("n1", "n2", "heartbeat:term=1");
    sched.send("n2", "n3", "vote_req:term=2");
    sched.clock.tick(60);
    let _ = sched.deliver_ready();

    sched.record(
        "partition_n1_from_quorum_n2_n3",
        state_map(&[
            ("partition", String::from("n1|n2,n3")),
            ("leader_a", String::from("n1")),
            ("leader_b", String::from("n2")),
            ("term_a", term_a.to_string()),
            ("term_b", term_b.to_string()),
        ]),
    );

    let majority_acks = 2_u64;
    let minority_acks = 1_u64;
    let quorum = 2_u64;

    let committed_b = majority_acks >= quorum;
    let committed_a = inject_bug || minority_acks >= quorum;

    sched.record(
        "concurrent_writes_during_partition",
        state_map(&[
            ("partition", String::from("n1|n2,n3")),
            ("committed_a", committed_a.to_string()),
            ("committed_b", committed_b.to_string()),
            ("term_a", term_a.to_string()),
            ("term_b", term_b.to_string()),
        ]),
    );

    if committed_a && committed_b {
        return (
            false,
            String::from(
                "split-brain: minority leader n1 committed concurrently with majority leader n2",
            ),
            sched.trace,
        );
    }

    sched.crash_node("n3");
    sched.restart_node("n3");
    sched.heal_partition();
    sched.send("n2", "n1", "append_entries:term=2");
    sched.clock.tick(60);
    let delivered = sched.deliver_ready();
    if !delivered.is_empty() {
        term_a = term_b;
    }
    sched.record(
        "heal_partition_and_reconcile",
        state_map(&[
            ("partition", String::from("healed")),
            ("term_a", term_a.to_string()),
            ("term_b", term_b.to_string()),
            ("committed_a", committed_a.to_string()),
            ("committed_b", committed_b.to_string()),
        ]),
    );

    (
        true,
        String::from("quorum fencing prevented dual-leader commits across partition"),
        sched.trace,
    )
}

#[must_use]
pub fn run_scenario(scenario: DstScenario, seeds: &[u64], inject_bug: bool) -> ScenarioOutcome {
    let mut run_count = 0_u64;
    let mut last_trace = Vec::new();
    let mut last_detail = String::new();
    for &seed in seeds {
        run_count += 1;
        let (ok, detail, trace) = match scenario {
            DstScenario::ClockSkewBug => run_clock_skew_seed(seed, inject_bug),
            DstScenario::SimulatedPartitionSplit => run_partition_split_seed(seed, inject_bug),
        };
        if !ok {
            let inv = match scenario {
                DstScenario::ClockSkewBug => "single_active_lease_under_clock_skew",
                DstScenario::SimulatedPartitionSplit => "no_split_brain_dual_leader_commits",
            };
            return ScenarioOutcome {
                scenario: String::from(scenario.as_str()),
                passed: false,
                seeds_run: run_count,
                failing_seed: Some(seed),
                violated_invariant: Some(String::from(inv)),
                detail,
                trace,
            };
        }
        last_detail = detail;
        last_trace = trace;
    }
    ScenarioOutcome {
        scenario: String::from(scenario.as_str()),
        passed: true,
        seeds_run: run_count,
        failing_seed: None,
        violated_invariant: None,
        detail: last_detail,
        trace: last_trace,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DstOptions {
    pub scenario: String,
    pub seeds: u64,
    pub exact_seed: Option<u64>,
    pub inject_bug: bool,
}

#[allow(clippy::missing_errors_doc)]
pub fn run_dst_suite(options: &DstOptions) -> Result<DstReport, DstError> {
    if options.exact_seed.is_none() && options.seeds == 0 {
        return Err(DstError::InvalidOption(String::from(
            "--seeds must be at least 1",
        )));
    }
    let scenarios = DstScenario::parse_selection(&options.scenario)?;
    let seed_list: Vec<u64> = if let Some(exact) = options.exact_seed {
        vec![exact]
    } else {
        (1..=options.seeds).collect()
    };
    let mut outcomes = Vec::with_capacity(scenarios.len());
    let mut total_seeds = 0_u64;
    let mut all_passed = true;
    for sc in scenarios {
        let outcome = run_scenario(sc, &seed_list, options.inject_bug);
        total_seeds += outcome.seeds_run;
        if !outcome.passed {
            all_passed = false;
        }
        outcomes.push(outcome);
    }
    let verdict = if let Some(fail) = outcomes.iter().find(|o| !o.passed) {
        let seed = fail.failing_seed.unwrap_or(0);
        let witness = ReplayToken {
            seed,
            swarm_mask: SwarmMask::for_seed(seed),
            step_limit: DEFAULT_STEP_LIMIT,
        }
        .encode();
        ProofVerdict::Violated {
            invariant: fail
                .violated_invariant
                .clone()
                .unwrap_or(fail.scenario.clone()),
            detail: fail.detail.clone(),
            witness,
        }
    } else {
        ProofVerdict::Sampled {
            accepted: total_seeds,
            rejected: 0,
            masked_bits: 0,
        }
    };
    Ok(DstReport {
        passed: all_passed,
        total_seeds,
        verdict,
        outcomes,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn write_failing_trace(report: &DstReport, dest: &Path) -> Result<bool, DstError> {
    let Some(failing) = report.outcomes.iter().find(|o| !o.passed) else {
        return Ok(false);
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| DstError::Io(e.to_string()))?;
    }
    fs::write(dest, failing.trace_json()).map_err(|e| DstError::Io(e.to_string()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::formal::{ProofVerdict, UnknownReason};
    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        DstError, DstOptions, DstScenario, FaultConfig, FaultScheduler, ReachKind, ReachSiteSpec,
        ReachTracker, ReplayToken, SeededRng, SwarmMask, TargetDstOptions, VirtualClock,
        load_repo_dst_config, parse_seed_spec, run_dst_suite, run_target_dst_campaign,
        write_failing_trace,
    };

    type FnHandler = Box<dyn Fn(&str) -> (i32, String)>;

    struct FnExec {
        handler: FnHandler,
        commands: RefCell<Vec<String>>,
    }

    impl FnExec {
        fn new(handler: impl Fn(&str) -> (i32, String) + 'static) -> Self {
            Self {
                handler: Box::new(handler),
                commands: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandExecutor for FnExec {
        fn run_shell(&self, command: &str, _cwd: &Path) -> CommandOutput {
            self.commands.borrow_mut().push(command.to_owned());
            let (exit_code, stdout) = (self.handler)(command);
            CommandOutput {
                exit_code,
                stdout,
                stderr: String::new(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, program: &str, _args: &[&str], cwd: &Path) -> CommandOutput {
            self.run_shell(program, cwd)
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-dst-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn seeded_rng_is_deterministic_and_covers_edge_bounds() {
        let mut a = SeededRng::new(42);
        let mut b = SeededRng::new(42);
        for _ in 0..16 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        assert_eq!(a.next_range(0), 0);
        assert_eq!(a.next_range(1), 0);
        assert!(!a.next_bool(0));
        assert!(a.next_bool(100));
        let mut items = vec![1, 2, 3, 4, 5];
        a.shuffle(&mut items);
        assert_eq!(items.len(), 5);
        let zero_seed = SeededRng::new(0);
        assert_ne!(zero_seed.state, 0);
    }

    #[test]
    fn swarm_mask_and_replay_token_roundtrip_and_validate() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(SwarmMask::ALL.active_count(), 64);
        assert_eq!(SwarmMask::NONE.active_count(), 0);
        assert_eq!(SwarmMask::normalize_subset(0, 3), SwarmMask(8));
        assert_eq!(SwarmMask::normalize_subset(u64::MAX, 3), SwarmMask(!8));
        assert!(!SwarmMask::ALL.is_enabled(64));
        for seed in 1..=64_u64 {
            let mask = SwarmMask::for_seed(seed);
            assert!(mask.active_count() >= 1 && mask.active_count() < 64);
            assert_eq!(u64::from(mask.active_count()) + mask.masked_count(), 64);
            assert!(mask.to_hex().starts_with("0x"));
        }
        let _ = (0..512_u64).map(SwarmMask::for_seed).count();
        assert!(SwarmMask(1).is_enabled(0));
        assert!(!SwarmMask(1).is_enabled(1));

        let tok = ReplayToken {
            seed: 99,
            swarm_mask: SwarmMask::for_seed(99),
            step_limit: 2_500,
        };
        let encoded = tok.encode();
        assert!(encoded.starts_with("rt1_"));
        assert_eq!(ReplayToken::decode(&encoded)?, tok);

        let mut bad_sum = encoded.clone();
        bad_sum.pop();
        bad_sum.push(if encoded.ends_with('a') { 'b' } else { 'a' });
        let utf8_56 = format!("rt1_€{}", "0".repeat(53));
        for invalid in [
            "bad_prefix",
            "rt1_short",
            &utf8_56,
            &format!("rt1_{}", "z".repeat(56)),
            &bad_sum,
        ] {
            assert!(ReplayToken::decode(invalid).is_err(), "invalid={invalid}");
        }
        Ok(())
    }

    #[test]
    fn reach_tracker_and_seed_specs_cover_all_assertions() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(parse_seed_spec("0")?, Vec::<u64>::new());
        assert_eq!(parse_seed_spec("3")?, vec![1, 2, 3]);
        assert_eq!(parse_seed_spec("5..8")?, vec![5, 6, 7]);
        assert_eq!(parse_seed_spec("8..5")?, Vec::<u64>::new());
        assert_eq!(parse_seed_spec("5..=7")?, vec![5, 6, 7]);
        assert_eq!(parse_seed_spec("9..=7")?, Vec::<u64>::new());
        for bad in ["abc", "a..5", "5..b", "a..=5", "5..=b"] {
            assert!(parse_seed_spec(bad).is_err());
        }
        for bad_site in ["no_colon", "bogus:site", "always:   "] {
            assert!(ReachSiteSpec::parse(bad_site).is_err());
        }
        assert_eq!(ReachKind::Always.as_str(), "always");
        assert_eq!(ReachKind::Sometimes.as_str(), "sometimes");
        assert_eq!(ReachKind::Reachable.as_str(), "reachable");
        assert_eq!(ReachKind::Unreachable.as_str(), "unreachable");

        let specs = vec![
            ReachSiteSpec::parse("always:boot")?,
            ReachSiteSpec::parse("sometimes:retry")?,
            ReachSiteSpec::parse("reachable:heal")?,
            ReachSiteSpec::parse("unreachable:corrupt")?,
        ];
        let mut tracker = ReachTracker::new(&specs);
        tracker.ingest_seed_output(
            "RATCHET_REACH:boot:true\nRATCHET_REACH:retry:0\nRATCHET_REACH:ignored:bad\nRATCHET_REACH:nocolon\n{\"no_reach\":1}",
        );
        tracker.ingest_seed_output(
            "{\"ratchet_reach\":{\"boot\":1,\"retry\":true,\"heal\":2,\"corrupt\":false,\"neg\":-1,\"zero\":0,\"str\":\"x\"}}",
        );
        assert!(tracker.observed().contains_key("boot"));
        assert_eq!(tracker.evaluate(2), None);
        assert!(tracker.to_json_value().to_json().contains("\"boot\""));

        let mut fail_always = ReachTracker::new(&[ReachSiteSpec::parse("always:boot")?]);
        fail_always.ingest_seed_output("RATCHET_REACH:boot:false");
        assert!(fail_always.evaluate(1).is_some());

        let fail_some = ReachTracker::new(&[ReachSiteSpec::parse("sometimes:retry")?]);
        assert!(fail_some.evaluate(2).is_some());

        let fail_reach = ReachTracker::new(&[ReachSiteSpec::parse("reachable:heal")?]);
        assert!(fail_reach.evaluate(2).is_some());

        let mut fail_unreach = ReachTracker::new(&[ReachSiteSpec::parse("unreachable:bad")?]);
        fail_unreach.ingest_seed_output("{\"reach\":{\"bad\":3}}");
        assert!(fail_unreach.evaluate(1).is_some());
        Ok(())
    }

    #[test]
    fn target_dst_campaign_drives_commands_reach_and_diversity()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("campaign-a");
        assert_eq!(load_repo_dst_config(&dir)?, None);

        let ok_exec = FnExec::new(|cmd| (0, format!("RATCHET_REACH:boot:true\n{cmd}")));
        assert_eq!(ok_exec.run_program("echo", &[], &dir).exit_code, 0);
        let no_cmd = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &ok_exec)?;
        assert!(!no_cmd.passed);
        let is_no_cmd = matches!(
            no_cmd.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::NoTrials,
                ..
            }
        );
        assert!(is_no_cmd);

        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\n\n[dst]\ncommand = \"sim-bin\"\nseeds = 3\nseed_env = \"MY_SEED\"\nswarm_mask_env = \"MY_MASK\"\nstep_limit = 500\nreach_sites = [\"always:boot\", \"reachable:heal\"]\nrequire_diversity = true\n",
        );
        let unhit = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &ok_exec)?;
        assert!(!unhit.passed);
        assert!(unhit.to_json().contains("reach:reachable:heal"));

        let hit_exec = FnExec::new(|cmd| {
            (
                0,
                format!("RATCHET_REACH:boot:true\nRATCHET_REACH:heal:1\n{cmd}"),
            )
        });
        let green = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &hit_exec)?;
        assert!(green.passed);
        assert_eq!(green.accepted_trials, 3);
        assert!(green.format_text().contains("verdict=sampled"));
        assert!(green.to_json().contains("\"status\":\"sampled\""));

        let zero_res = run_target_dst_campaign(
            &dir,
            &TargetDstOptions {
                seeds_spec: Some(String::from("0")),
                ..TargetDstOptions::default()
            },
            &hit_exec,
        );
        let zero_seeds = zero_res?;
        let is_zero = matches!(
            zero_seeds.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::NoTrials,
                ..
            }
        );
        assert!(is_zero);

        let same_exec = FnExec::new(|_| {
            (
                0,
                String::from("RATCHET_REACH:boot:true\nRATCHET_REACH:heal:1"),
            )
        });
        let undiverse = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &same_exec)?;
        let is_drifted = matches!(
            undiverse.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::DriftedReplay,
                ..
            }
        );
        assert!(is_drifted);

        let rej_exec = FnExec::new(|_| (0, String::from("RATCHET_DST_TRIAL:rejected")));
        let all_rej = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &rej_exec)?;
        let is_all_rej = matches!(
            all_rej.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::AllRejected,
                ..
            }
        );
        assert!(is_all_rej);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn target_dst_campaign_replays_failures_and_validates_config()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("campaign-b");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[dst]\ncommand = \"sim-bin\"\nseeds = 3\nseed_env = \"MY_SEED\"\nswarm_mask_env = \"MY_MASK\"\n",
        );
        let hit_exec = FnExec::new(|cmd| (0, format!("ok:{cmd}")));
        let crash_exec = FnExec::new(|cmd| {
            if cmd.contains("MY_SEED='2'") {
                (1, String::from("boom on seed 2"))
            } else {
                (0, String::from("ok"))
            }
        });
        let crashed = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &crash_exec)?;
        assert!(!crashed.passed);
        assert_eq!(crashed.failing_seed, Some(2));
        let token = crashed.replay_token.clone().unwrap_or_default();
        assert!(crashed.format_text().contains("--replay rt1_"));
        assert!(crashed.to_json().contains("rt1_"));

        let rep_res = run_target_dst_campaign(
            &dir,
            &TargetDstOptions {
                replay: Some(token),
                ..TargetDstOptions::default()
            },
            &crash_exec,
        );
        let replayed = rep_res?;
        assert_eq!(replayed.failing_seed, Some(2));
        assert_eq!(replayed.seeds_run, 1);

        let ex_res = run_target_dst_campaign(
            &dir,
            &TargetDstOptions {
                exact_seed: Some(7),
                ..TargetDstOptions::default()
            },
            &hit_exec,
        );
        let exact = ex_res?;
        assert!(exact.passed && exact.seeds_run == 1);

        assert!(
            run_target_dst_campaign(
                &dir,
                &TargetDstOptions {
                    seed_env: Some(String::from("1BAD")),
                    ..TargetDstOptions::default()
                },
                &hit_exec,
            )
            .is_err()
        );
        assert!(
            run_target_dst_campaign(
                &dir,
                &TargetDstOptions {
                    swarm_mask_env: Some(String::from("1BAD")),
                    ..TargetDstOptions::default()
                },
                &hit_exec,
            )
            .is_err()
        );

        fs::write(dir.join("ratchet.toml"), "[dst]\nseeds = \"1..3\"\n")?;
        assert!(load_repo_dst_config(&dir)?.is_some());
        fs::write(dir.join("ratchet.toml"), "[project]\nname = \"no-dst\"\n")?;
        assert_eq!(load_repo_dst_config(&dir)?, None);
        fs::write(dir.join("ratchet.toml"), "[dst]\nreach_sites = [1]\n")?;
        assert!(load_repo_dst_config(&dir).is_err());
        fs::write(dir.join("ratchet.toml"), "not = [")?;
        assert!(load_repo_dst_config(&dir).is_err());
        fs::write(dir.join("ratchet.toml"), [0xff])?;
        assert!(load_repo_dst_config(&dir).is_err());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn virtual_clock_separates_monotonic_and_wall_jumps() {
        let mut clock = VirtualClock::new(10_000);
        let t1 = clock.schedule_timer("lease", 500);
        assert_eq!(t1, 1);
        clock.tick(200);
        assert_eq!(clock.monotonic_ms(), 200);
        assert_eq!(clock.wall_ms(), 10_200);
        clock.jump_wall(1_000);
        assert_eq!(clock.monotonic_ms(), 200);
        assert_eq!(clock.wall_ms(), 11_200);
        assert_eq!(clock.pop_expired_monotonic().len(), 0);
        let wall_fired = clock.pop_expired_wall();
        assert_eq!(wall_fired.len(), 1);
        assert_eq!(wall_fired[0].label, "lease");
        assert_eq!(clock.pop_expired_wall().len(), 0);

        let _t2 = clock.schedule_timer("retry", 100);
        clock.jump_wall(-5_000);
        clock.tick(100);
        let mono_fired = clock.pop_expired_monotonic();
        assert_eq!(mono_fired.len(), 1);
        assert_eq!(mono_fired[0].label, "retry");
    }

    #[test]
    fn fault_scheduler_handles_partitions_reorders_duplicates_and_crashes() {
        let cfg = FaultConfig {
            reorder_pct: 100,
            duplicate_pct: 100,
            drop_pct: 0,
            max_delay_ms: 5,
        };
        let mut sched = FaultScheduler::new(7, 1_000, cfg, &["a", "b"]);
        sched.nodes.entry(String::from("a")).and_modify(|a| {
            a.durable.insert(String::from("k"), String::from("durable"));
            a.volatile
                .insert(String::from("temp"), String::from("ephemeral"));
        });
        sched.send("a", "b", "m1");
        sched.send("a", "b", "m2");
        assert!(sched.in_flight.len() >= 2);
        let early = sched.deliver_ready();
        assert_eq!(early.len(), 0);
        sched.clock.tick(10);
        let delivered = sched.deliver_ready();
        assert!(delivered.len() >= 2);

        sched.set_partition(&["a"], &["b"]);
        assert!(sched.is_partitioned("a", "b"));
        assert!(sched.is_partitioned("b", "a"));
        sched.send("a", "b", "blocked");
        assert_eq!(sched.in_flight.len(), 0);
        sched.heal_partition();
        assert!(!sched.is_partitioned("a", "b"));

        sched.send("a", "b", "dropped_when_dead");
        sched.crash_node("b");
        sched.clock.tick(10);
        assert_eq!(sched.deliver_ready().len(), 0);
        sched.restart_node("b");
        sched.crash_node("unknown_node");
        sched.restart_node("unknown_node");

        sched.crash_node("a");
        assert!(!sched.nodes["a"].alive);
        assert!(sched.nodes["a"].volatile.is_empty());
        sched.restart_node("a");
        assert!(sched.nodes["a"].alive);
        assert_eq!(
            sched.nodes["a"].volatile.get("k").map(String::as_str),
            Some("durable")
        );
        assert!(!sched.nodes["a"].volatile.contains_key("temp"));
    }

    #[test]
    fn dst_suite_passes_clean_and_reproduces_bugs_deterministically_by_seed()
    -> Result<(), Box<dyn std::error::Error>> {
        let clean = run_dst_suite(&DstOptions {
            scenario: String::from("all"),
            seeds: 8,
            exact_seed: None,
            inject_bug: false,
        })?;
        assert!(clean.passed);
        assert_eq!(clean.outcomes.len(), 2);
        assert_eq!(clean.total_seeds, 16);
        assert!(clean.format_text().contains("ratchet dst: pass"));
        assert!(clean.to_json().contains("\"passed\":true"));
        assert!(clean.outcomes[0].trace_json().contains("\"seed\":null"));

        let dir = temp_dir("trace");
        let trace_path = dir.join("sub/trace.json");
        assert!(!write_failing_trace(&clean, &trace_path)?);

        let clock_bug = run_dst_suite(&DstOptions {
            scenario: String::from("clock-skew-bug"),
            seeds: 8,
            exact_seed: None,
            inject_bug: true,
        })?;
        assert!(!clock_bug.passed);
        let failing_seed = clock_bug.outcomes[0].failing_seed.unwrap_or(0);
        assert!(failing_seed > 0);
        let text = clock_bug.format_text();
        assert!(text.contains(&format!("SEED={failing_seed}")));

        let replay = run_dst_suite(&DstOptions {
            scenario: String::from("clock-skew-bug"),
            seeds: 1,
            exact_seed: Some(failing_seed),
            inject_bug: true,
        })?;
        assert!(!replay.passed);
        assert_eq!(replay.outcomes[0].trace, clock_bug.outcomes[0].trace);
        assert!(write_failing_trace(&replay, &trace_path)?);
        let written = fs::read_to_string(&trace_path)?;
        assert!(written.contains("single_active_lease_under_clock_skew"));

        let part_bug = run_dst_suite(&DstOptions {
            scenario: String::from("simulated-partition-split"),
            seeds: 4,
            exact_seed: None,
            inject_bug: true,
        })?;
        assert!(!part_bug.passed);
        assert!(
            part_bug
                .to_json()
                .contains("no_split_brain_dual_leader_commits")
        );

        assert!(matches!(
            DstScenario::parse_selection("bogus"),
            Err(DstError::UnknownScenario(_))
        ));
        assert!(matches!(
            run_dst_suite(&DstOptions {
                scenario: String::from("all"),
                seeds: 0,
                exact_seed: None,
                inject_bug: false,
            }),
            Err(DstError::InvalidOption(_))
        ));

        let blocker = dir.join("file_blocker");
        fs::write(&blocker, "x")?;
        assert!(matches!(
            write_failing_trace(&replay, &blocker.join("out.json")),
            Err(DstError::Io(_))
        ));
        assert!(matches!(
            write_failing_trace(&replay, &dir),
            Err(DstError::Io(_))
        ));
        assert!(matches!(
            write_failing_trace(&replay, Path::new("")),
            Err(DstError::Io(_))
        ));

        assert_ne!(DstError::UnknownScenario(String::from("x")).to_string(), "");
        assert_ne!(DstError::InvalidOption(String::from("x")).to_string(), "");
        assert_ne!(DstError::Io(String::from("x")).to_string(), "");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
