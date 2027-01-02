#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::CONFIG_FILENAME;
use crate::json::JsonValue;
use crate::telemetry::measure_child_cpu;
use crate::toml::{TomlValue, format_toml_key, parse_toml};
use std::collections::BTreeMap;
use std::fs::{self};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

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

pub(super) fn load_thresholds_text(root: &Path, file: &Path) -> (PathBuf, String) {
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

pub(super) fn apply_set_ceiling(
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

pub(super) fn format_outcome_lines(outcome: &BudgetOutcome) -> Vec<String> {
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
