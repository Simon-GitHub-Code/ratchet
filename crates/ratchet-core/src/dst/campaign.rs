use crate::crypto::sha256_hex;
use crate::formal::{ProofVerdict, UnknownReason};
use crate::json::JsonValue;
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use super::{
    DEFAULT_SEED_ENV, DEFAULT_STEP_LIMIT, DEFAULT_SWARM_MASK_ENV, DstError, ReachSiteSpec,
    ReachTracker, ReplayToken, SwarmMask,
};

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
