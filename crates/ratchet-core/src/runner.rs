use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
#[cfg(unix)]
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::attest::{
    DEFAULT_REVIEW_PUB_FILE, ReviewAttestation, VerifyReviewOptions, default_attestation_dir,
    load_key_32, review_attestation_path, verify_review_attestation,
};
use crate::ci_ops::{append_jsonl, read_jsonl};
use crate::config::{CONFIG_FILENAME, GateConfig, GuardConfig, RatchetConfig, glob_matches};
use crate::crypto::sha256_hex;
use crate::gates::{
    DiffGateOptions, FlagsOptions, check_workflow, run_flags, run_markers, run_prose,
    subject_faults,
};
use crate::git::{git_dirs, read_head};
use crate::json::{JsonValue, parse_json};
use crate::telemetry::{emit_gate_run_telemetry, measure_child_cpu, read_children_cpu_seconds};
use crate::toml::{TomlValue, parse_toml};
use crate::triggers::{BINDING_REL, extract_markdown_section, parse_binding_gate_rows};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

pub trait CommandExecutor {
    fn run_shell(&self, command: &str, cwd: &Path) -> CommandOutput;
    fn run_program(&self, program: &str, args: &[&str], cwd: &Path) -> CommandOutput;
    fn supports_parallel(&self) -> bool {
        false
    }
}

pub struct SystemExecutor;

impl CommandExecutor for SystemExecutor {
    fn supports_parallel(&self) -> bool {
        true
    }

    fn run_shell(&self, command: &str, cwd: &Path) -> CommandOutput {
        self.run_program("bash", &["-euo", "pipefail", "-c", command], cwd)
    }

    fn run_program(&self, program: &str, args: &[&str], cwd: &Path) -> CommandOutput {
        let start = Instant::now();
        let output = Command::new(program).args(args).current_dir(cwd).output();
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        match output {
            Ok(out) => CommandOutput {
                exit_code: out.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                duration_ms,
            },
            Err(err) => CommandOutput {
                exit_code: 127,
                stdout: String::new(),
                stderr: err.to_string(),
                duration_ms,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckFilter {
    pub tiers: Vec<String>,
    pub gate: Option<String>,
    pub gates: Vec<String>,
    pub first: Vec<String>,
    pub serial: Vec<String>,
    pub fail_fast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRunResult {
    pub name: String,
    pub tier: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub over_ceiling: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub passed: bool,
    pub total_ms: u64,
    pub results: Vec<GateRunResult>,
    pub ceiling_warnings: Vec<String>,
}

impl CheckReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let items = self
            .results
            .iter()
            .map(|r| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(r.name.clone())),
                    (String::from("tier"), JsonValue::Str(r.tier.clone())),
                    (String::from("command"), JsonValue::Str(r.command.clone())),
                    (String::from("passed"), JsonValue::Bool(r.passed)),
                    (
                        String::from("exit_code"),
                        JsonValue::I64(i64::from(r.exit_code)),
                    ),
                    (String::from("duration_ms"), JsonValue::U64(r.duration_ms)),
                    (
                        String::from("over_ceiling"),
                        JsonValue::Bool(r.over_ceiling),
                    ),
                ])
            })
            .collect();
        let warnings = self
            .ceiling_warnings
            .iter()
            .cloned()
            .map(JsonValue::Str)
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("total_ms"), JsonValue::U64(self.total_ms)),
            (String::from("results"), JsonValue::Array(items)),
            (String::from("ceiling_warnings"), JsonValue::Array(warnings)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for res in &self.results {
            let status = if res.passed { "PASS" } else { "FAIL" };
            let _ = writeln!(
                out,
                "[{status}] tier {} {} ({}ms)",
                res.tier, res.name, res.duration_ms
            );
            if !res.passed && !res.stderr.trim().is_empty() {
                let _ = writeln!(out, "  {}", res.stderr.trim());
            }
        }
        for warn in &self.ceiling_warnings {
            let _ = writeln!(out, "WARN: {warn}");
        }
        let verdict = if self.passed { "ok" } else { "failed" };
        let _ = writeln!(
            out,
            "ratchet check: {verdict} ({} gates, {}ms)",
            self.results.len(),
            self.total_ms
        );
        out
    }
}

fn tier_rank(tier: &str) -> u8 {
    match tier {
        "0" => 0,
        "1" => 1,
        "2" => 2,
        _ => 3,
    }
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn run_gates(
    config: &RatchetConfig,
    root: &Path,
    filter: &CheckFilter,
    executor: &dyn CommandExecutor,
) -> CheckReport {
    let mut selected: Vec<&GateConfig> = config
        .gates
        .iter()
        .filter(|g| {
            if filter.gate.is_some() || !filter.gates.is_empty() {
                filter.gate.as_deref() == Some(g.name.as_str())
                    || filter.gates.iter().any(|wanted| wanted == &g.name)
            } else {
                filter.tiers.iter().any(|t| t == &g.tier)
            }
        })
        .collect();
    selected.sort_by_key(|g| tier_rank(&g.tier));
    let first_set: BTreeSet<&str> = filter.first.iter().map(String::as_str).collect();
    if !first_set.is_empty() || !filter.serial.is_empty() {
        let serial_pos = |name: &str| {
            filter
                .serial
                .iter()
                .position(|s| s == name)
                .unwrap_or(usize::MAX)
        };
        selected.sort_by_key(|g| {
            let phase = u8::from(!first_set.contains(g.name.as_str()));
            (phase, tier_rank(&g.tier), serial_pos(&g.name))
        });
    }

    let mut results = Vec::new();
    let mut ceiling_warnings = Vec::new();
    let mut tier_totals: BTreeMap<&str, u64> = BTreeMap::new();
    let mut total_ms = 0u64;
    let mut all_passed = true;
    let mut first_failed = false;

    for gate in selected {
        if first_failed && !first_set.contains(gate.name.as_str()) {
            break;
        }
        let out = executor.run_shell(&gate.command, root);
        let passed = out.exit_code == 0;
        if !passed {
            all_passed = false;
            if first_set.contains(gate.name.as_str()) {
                first_failed = true;
            }
        }
        total_ms = total_ms.saturating_add(out.duration_ms);
        *tier_totals.entry(gate.tier.as_str()).or_insert(0) += out.duration_ms;

        emit_gate_run_telemetry(
            root,
            &config.project.name,
            &gate.name,
            &gate.tier,
            passed,
            out.duration_ms,
            false,
        );

        let limit_secs = config
            .ceilings
            .per_gate
            .get(&gate.name)
            .copied()
            .or_else(|| gate.timeout_seconds.map(|s| s as f64));
        let over_ceiling = limit_secs.is_some_and(|secs| (out.duration_ms as f64) > secs * 1000.0);
        if over_ceiling && let Some(secs) = limit_secs {
            ceiling_warnings.push(format!(
                "gate '{}' took {}ms exceeding ceiling {}s",
                gate.name, out.duration_ms, secs
            ));
        }

        results.push(GateRunResult {
            name: gate.name.clone(),
            tier: gate.tier.clone(),
            command: gate.command.clone(),
            passed,
            exit_code: out.exit_code,
            duration_ms: out.duration_ms,
            over_ceiling,
            stdout: out.stdout,
            stderr: out.stderr,
        });
        if !passed && filter.fail_fast {
            break;
        }
    }

    for (tier, ceiling) in [
        ("0", config.ceilings.tier0_seconds),
        ("1", config.ceilings.tier1_seconds),
        ("2", config.ceilings.tier2_seconds),
    ] {
        if let (Some(ms), Some(secs)) = (tier_totals.get(tier), ceiling)
            && (*ms as f64) > secs * 1000.0
        {
            ceiling_warnings.push(format!("tier {tier} took {ms}ms exceeding ceiling {secs}s"));
        }
    }

    CheckReport {
        passed: all_passed,
        total_ms,
        results,
        ceiling_warnings,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParallelRecipeOptions {
    pub runner: String,
    pub recipes: Vec<String>,
    pub jobs: usize,
    pub first: Vec<String>,
    pub serial_groups: Vec<Vec<String>>,
    pub alone: Vec<String>,
    pub wide: Vec<String>,
    pub fail_fast: bool,
    pub partial: bool,
    pub budget: Option<String>,
    pub report: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParallelRecipeOutcome {
    pub passed: bool,
    pub stdout: String,
    pub results: Vec<GateRunResult>,
}

struct TimedGateRun {
    result: GateRunResult,
    cpu_secs: f64,
}

fn run_one_recipe(
    root: &Path,
    runner_words: &[String],
    recipe: &str,
    wide_jobs: Option<usize>,
) -> TimedGateRun {
    let mut parts: Vec<String> = runner_words.to_vec();
    parts.extend(recipe.split_whitespace().map(str::to_owned));
    let command_str = parts.join(" ");
    let start = Instant::now();
    let Some((prog, args)) = parts.split_first() else {
        return TimedGateRun {
            result: GateRunResult {
                name: recipe.to_owned(),
                tier: String::new(),
                command: command_str,
                passed: false,
                exit_code: 127,
                duration_ms: 0,
                over_ceiling: false,
                stdout: String::new(),
                stderr: String::from("empty runner command"),
            },
            cpu_secs: 0.0,
        };
    };
    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(root);
    if let Some(j) = wide_jobs {
        cmd.env("RATCHET_JOBS", j.to_string());
    }
    let (out, cpu_secs) = measure_child_cpu(|| cmd.output());
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let result = match out {
        Ok(o) => {
            let exit_code = o.status.code().unwrap_or(1);
            GateRunResult {
                name: recipe.to_owned(),
                tier: String::new(),
                command: command_str,
                passed: exit_code == 0,
                exit_code,
                duration_ms,
                over_ceiling: false,
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            }
        }
        Err(err) => GateRunResult {
            name: recipe.to_owned(),
            tier: String::new(),
            command: command_str,
            passed: false,
            exit_code: 127,
            duration_ms,
            over_ceiling: false,
            stdout: String::new(),
            stderr: err.to_string(),
        },
    };
    TimedGateRun { result, cpu_secs }
}

fn build_phase_units(recipes: &[String], serial_groups: &[Vec<String>]) -> Vec<Vec<String>> {
    let phase_set: BTreeSet<&str> = recipes.iter().map(String::as_str).collect();
    let mut group_of: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, group) in serial_groups.iter().enumerate() {
        for member in group {
            if phase_set.contains(member.as_str()) {
                group_of.entry(member.as_str()).or_insert(idx);
            }
        }
    }
    let mut emitted_groups = BTreeSet::new();
    let mut units = Vec::new();
    for recipe in recipes {
        if let Some(&gidx) = group_of.get(recipe.as_str()) {
            if emitted_groups.insert(gidx) {
                let members: Vec<String> = serial_groups[gidx]
                    .iter()
                    .filter(|m| phase_set.contains(m.as_str()))
                    .cloned()
                    .collect();
                units.push(members);
            }
        } else {
            units.push(vec![recipe.clone()]);
        }
    }
    units
}

fn run_phase_units(
    root: &Path,
    runner_words: &[String],
    units: &[Vec<String>],
    jobs: usize,
    wide_set: &BTreeSet<&str>,
    fail_fast: bool,
) -> Vec<TimedGateRun> {
    if units.is_empty() {
        return Vec::new();
    }
    let wide_count = units
        .iter()
        .filter(|u| u.iter().any(|r| wide_set.contains(r.as_str())))
        .count();
    let wide_share = if wide_count > 0 {
        (jobs / wide_count.min(jobs).max(1)).max(1)
    } else {
        jobs
    };
    let next_idx = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let (next_ref, stopped_ref) = (&next_idx, &stopped);
    let (tx, rx) = mpsc::channel();
    let workers = jobs.max(1).min(units.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let worker_tx = tx.clone();
            scope.spawn(move || {
                loop {
                    if fail_fast && stopped_ref.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= units.len() {
                        break;
                    }
                    for recipe in &units[idx] {
                        if fail_fast && stopped_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        let wj = wide_set.contains(recipe.as_str()).then_some(wide_share);
                        let timed = run_one_recipe(root, runner_words, recipe, wj);
                        if !timed.result.passed {
                            stopped_ref.store(true, Ordering::Relaxed);
                        }
                        let _ = worker_tx.send(timed);
                    }
                }
            });
        }
    });
    drop(tx);
    rx.into_iter().collect()
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn run_parallel_recipes(root: &Path, opts: &ParallelRecipeOptions) -> ParallelRecipeOutcome {
    let wall_start = Instant::now();
    let cpu_before = read_children_cpu_seconds();
    let runner_words: Vec<String> = opts.runner.split_whitespace().map(str::to_owned).collect();
    let jobs = opts.jobs.max(1);
    let first_set: BTreeSet<&str> = opts.first.iter().map(String::as_str).collect();
    let alone_set: BTreeSet<&str> = opts.alone.iter().map(String::as_str).collect();
    let wide_set: BTreeSet<&str> = opts.wide.iter().map(String::as_str).collect();

    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for recipe in &opts.recipes {
        if seen.insert(recipe.clone()) {
            ordered.push(recipe.clone());
        }
    }

    let mut alone_recipes = Vec::new();
    let mut first_recipes = Vec::new();
    let mut rest_recipes = Vec::new();
    for recipe in &ordered {
        if alone_set.contains(recipe.as_str()) {
            alone_recipes.push(recipe.clone());
        } else if first_set.contains(recipe.as_str()) {
            first_recipes.push(recipe.clone());
        } else {
            rest_recipes.push(recipe.clone());
        }
    }

    let mut all_timed = Vec::new();
    let first_units = build_phase_units(&first_recipes, &opts.serial_groups);
    let first_res = run_phase_units(
        root,
        &runner_words,
        &first_units,
        jobs,
        &wide_set,
        opts.fail_fast,
    );
    let first_failed = first_res.iter().any(|r| !r.result.passed);
    all_timed.extend(first_res);

    if !first_failed {
        let rest_units = build_phase_units(&rest_recipes, &opts.serial_groups);
        let rest_res = run_phase_units(
            root,
            &runner_words,
            &rest_units,
            jobs,
            &wide_set,
            opts.fail_fast,
        );
        all_timed.extend(rest_res);
    }

    let any_failed_so_far = all_timed.iter().any(|r| !r.result.passed);
    if !(first_failed || opts.fail_fast && any_failed_so_far) {
        for recipe in &alone_recipes {
            let wj = wide_set.contains(recipe.as_str()).then_some(jobs);
            let timed = run_one_recipe(root, &runner_words, recipe, wj);
            let failed = !timed.result.passed;
            all_timed.push(timed);
            if failed && opts.fail_fast {
                break;
            }
        }
    }

    let total_cpu_secs = (read_children_cpu_seconds() - cpu_before).max(0.0);
    let mut out = String::new();
    let mut failed_names = Vec::new();
    let mut all_results = Vec::with_capacity(all_timed.len());
    for timed in all_timed {
        let res = timed.result;
        let cpu_secs = timed.cpu_secs;
        let secs = res.duration_ms as f64 / 1000.0;
        let _ = writeln!(out, "==> {} <==", res.name);
        if !res.stdout.is_empty() {
            out.push_str(&res.stdout);
            if !res.stdout.ends_with('\n') {
                out.push('\n');
            }
        }
        if !res.stderr.is_empty() {
            out.push_str(&res.stderr);
            if !res.stderr.ends_with('\n') {
                out.push('\n');
            }
        }
        if res.passed {
            let _ = writeln!(out, "parallel: {}: green in {secs:.1}s", res.name);
        } else {
            failed_names.push(res.name.clone());
            let _ = writeln!(
                out,
                "parallel: {}: red (exit {}) in {secs:.1}s",
                res.name, res.exit_code
            );
        }
        if let Some(ref rep) = opts.report {
            let status = if res.passed { "green" } else { "failed" };
            let mut fields = vec![
                (String::from("key"), JsonValue::Str(res.name.clone())),
                (
                    String::from("seconds"),
                    JsonValue::Float(format!("{secs:.3}")),
                ),
                (
                    String::from("cpu"),
                    JsonValue::Float(format!("{cpu_secs:.3}")),
                ),
                (String::from("status"), JsonValue::Str(String::from(status))),
                (
                    String::from("exit"),
                    JsonValue::I64(i64::from(res.exit_code)),
                ),
            ];
            fields.extend(crate::ci_ops::run_stamp(root, None));
            let _ = append_jsonl(&root.join(rep), &JsonValue::Object(fields));
        }
        all_results.push(res);
    }

    let passed = failed_names.is_empty();
    let wall_secs = wall_start.elapsed().as_secs_f64();
    if let Some(ref rep) = opts.report {
        let mut fields = vec![
            (
                String::from("kind"),
                JsonValue::Str(String::from("parallel")),
            ),
            (
                String::from("seconds"),
                JsonValue::Float(format!("{wall_secs:.3}")),
            ),
            (
                String::from("cpu"),
                JsonValue::Float(format!("{total_cpu_secs:.3}")),
            ),
            (String::from("exit"), JsonValue::I64(i64::from(!passed))),
            (String::from("partial"), JsonValue::Bool(opts.partial)),
            (
                String::from("gates"),
                JsonValue::Array(ordered.into_iter().map(JsonValue::Str).collect()),
            ),
        ];
        if let Some(ref budget) = opts.budget {
            fields.push((String::from("budget"), JsonValue::Str(budget.clone())));
        }
        fields.extend(crate::ci_ops::run_stamp(root, None));
        let _ = append_jsonl(&root.join(rep), &JsonValue::Object(fields));
    }

    if passed {
        let _ = writeln!(out, "parallel: green ({} ran)", all_results.len());
    } else {
        let _ = writeln!(
            out,
            "parallel: red ({} failed of {} ran): {}",
            failed_names.len(),
            all_results.len(),
            failed_names.join(", ")
        );
    }

    ParallelRecipeOutcome {
        passed,
        stdout: out,
        results: all_results,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BiteFault {
    Write { path: String, content: String },
    Replace(Vec<(String, String, String)>),
    RegexReplace(Vec<(String, String, String)>),
    JsonPointer(Vec<(String, String, JsonValue)>),
    Remove(Vec<String>),
    Patch(String),
}

impl BiteFault {
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Write { .. } => "write",
            Self::Replace(_) => "replace",
            Self::RegexReplace(_) => "regex_replace",
            Self::JsonPointer(_) => "json_pointer",
            Self::Remove(_) => "remove",
            Self::Patch(_) => "patch",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BiteSpec {
    pub gate: String,
    pub name: String,
    pub expect: Vec<String>,
    pub forbid: Vec<String>,
    pub args: Vec<String>,
    pub reads: Vec<String>,
    pub allow_crash: bool,
    pub stage: bool,
    pub commit: bool,
    pub alone: bool,
    pub fault: BiteFault,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BitesConfig {
    pub setup: Vec<String>,
    pub bites: Vec<BiteSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiteOutcome {
    pub gate: String,
    pub name: String,
    pub fault_kind: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiteReport {
    pub passed: bool,
    pub outcomes: Vec<BiteOutcome>,
}

impl BiteReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for item in &self.outcomes {
            let status = if item.passed { "BIT" } else { "MISS" };
            let _ = writeln!(
                out,
                "[{status}] {} :: {} ({}) - {}",
                item.gate, item.name, item.fault_kind, item.detail
            );
        }
        let summary = if self.passed { "ok" } else { "failed" };
        let _ = writeln!(
            out,
            "ratchet bite: {summary} ({} bites)",
            self.outcomes.len()
        );
        out
    }
}

fn parse_bite_expect(tbl: &BTreeMap<String, TomlValue>) -> Vec<String> {
    match tbl.get("expect") {
        Some(TomlValue::Str(s)) => vec![s.clone()],
        Some(v) => v.as_string_list().unwrap_or_default(),
        None => Vec::new(),
    }
}

fn toml_to_json_value(val: &TomlValue) -> JsonValue {
    match val {
        TomlValue::Str(s) => JsonValue::Str(s.clone()),
        TomlValue::Int(n) => JsonValue::I64(*n),
        TomlValue::Float(f) => JsonValue::Float(format!("{f}")),
        TomlValue::Bool(b) => JsonValue::Bool(*b),
        TomlValue::Array(items) => JsonValue::Array(items.iter().map(toml_to_json_value).collect()),
        TomlValue::Table(map) => JsonValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), toml_to_json_value(v)))
                .collect(),
        ),
    }
}

#[derive(Clone, Debug)]
enum RxAtom {
    Any,
    Digit,
    Word,
    Space,
    Literal(char),
    Set {
        neg: bool,
        ranges: Vec<(char, char)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RxQuant {
    One,
    Opt,
    Star,
    Plus,
}

#[derive(Clone, Debug)]
struct MiniRegex {
    anchored_start: bool,
    anchored_end: bool,
    steps: Vec<(RxAtom, RxQuant)>,
}

impl RxAtom {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Digit => ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::Space => ch.is_ascii_whitespace(),
            Self::Literal(expected) => ch == *expected,
            Self::Set { neg, ranges } => {
                let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
                if *neg { !hit } else { hit }
            }
        }
    }
}

fn parse_rx_char_set(chars: &[char], start: usize) -> Option<(RxAtom, usize)> {
    let mut pos = start;
    let neg = chars.get(pos) == Some(&'^');
    if neg {
        pos += 1;
    }
    let mut ranges = Vec::new();
    while pos < chars.len() && chars[pos] != ']' {
        let lo = if chars[pos] == '\\' {
            pos += 1;
            *chars.get(pos)?
        } else {
            chars[pos]
        };
        pos += 1;
        if chars.get(pos) == Some(&'-') && chars.get(pos + 1).is_some_and(|&c| c != ']') {
            pos += 1;
            let hi = *chars.get(pos)?;
            pos += 1;
            ranges.push((lo, hi));
        } else {
            ranges.push((lo, lo));
        }
    }
    if chars.get(pos) != Some(&']') || ranges.is_empty() {
        return None;
    }
    Some((RxAtom::Set { neg, ranges }, pos + 1))
}

fn compile_mini_regex(pattern: &str) -> Option<MiniRegex> {
    if pattern.is_empty() {
        return None;
    }
    let chars: Vec<char> = pattern.chars().collect();
    let mut pos = 0;
    let anchored_start = chars.first() == Some(&'^');
    if anchored_start {
        pos += 1;
    }
    let anchored_end = chars.len() > pos
        && chars.last() == Some(&'$')
        && (chars.len() < 2 || chars[chars.len() - 2] != '\\');
    let end = if anchored_end {
        chars.len() - 1
    } else {
        chars.len()
    };
    let mut steps = Vec::new();
    while pos < end {
        let (atom, next_pos) = match chars[pos] {
            '.' => (RxAtom::Any, pos + 1),
            '[' => parse_rx_char_set(&chars[..end], pos + 1)?,
            '\\' => {
                let esc = *chars.get(pos + 1)?;
                let mapped = match esc {
                    'd' => RxAtom::Digit,
                    'w' => RxAtom::Word,
                    's' => RxAtom::Space,
                    'n' => RxAtom::Literal('\n'),
                    't' => RxAtom::Literal('\t'),
                    other => RxAtom::Literal(other),
                };
                (mapped, pos + 2)
            }
            ch => (RxAtom::Literal(ch), pos + 1),
        };
        pos = next_pos;
        let quant = match chars.get(pos).copied().filter(|_| pos < end) {
            Some('?') => {
                pos += 1;
                RxQuant::Opt
            }
            Some('*') => {
                pos += 1;
                RxQuant::Star
            }
            Some('+') => {
                pos += 1;
                RxQuant::Plus
            }
            _ => RxQuant::One,
        };
        steps.push((atom, quant));
    }
    (!steps.is_empty() || anchored_start || anchored_end).then_some(MiniRegex {
        anchored_start,
        anchored_end,
        steps,
    })
}

fn match_rx_steps(
    steps: &[(RxAtom, RxQuant)],
    anchored_end: bool,
    hay: &[(usize, char)],
    hpos: usize,
    line_byte_len: usize,
) -> Option<usize> {
    let Some((first, rest)) = steps.split_first() else {
        if anchored_end && hpos != hay.len() {
            return None;
        }
        return Some(hay.get(hpos).map_or(line_byte_len, |&(b, _)| b));
    };
    let (min_rep, max_rep) = match first.1 {
        RxQuant::One => (1usize, 1usize),
        RxQuant::Opt => (0, 1),
        RxQuant::Star => (0, hay.len().saturating_sub(hpos)),
        RxQuant::Plus => (1, hay.len().saturating_sub(hpos)),
    };
    let mut matched = 0usize;
    while matched < max_rep {
        if hay
            .get(hpos + matched)
            .is_some_and(|&(_, ch)| first.0.matches(ch))
        {
            matched += 1;
        } else {
            break;
        }
    }
    if matched < min_rep {
        return None;
    }
    for count in (min_rep..=matched).rev() {
        if let Some(end_byte) = match_rx_steps(rest, anchored_end, hay, hpos + count, line_byte_len)
        {
            return Some(end_byte);
        }
    }
    None
}

fn mini_regex_replace_first(
    text: &str,
    pattern: &str,
    replacement: &str,
) -> Result<String, String> {
    let Some(rx) = compile_mini_regex(pattern) else {
        return Err(format!("invalid regex pattern '{pattern}'"));
    };
    let mut line_offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let hay: Vec<(usize, char)> = line.char_indices().collect();
        let max_start = if rx.anchored_start { 0 } else { hay.len() };
        for start_idx in 0..=max_start {
            let start_byte = hay.get(start_idx).map_or(line.len(), |&(b, _)| b);
            if let Some(end_byte) =
                match_rx_steps(&rx.steps, rx.anchored_end, &hay, start_idx, line.len())
            {
                let abs_start = line_offset + start_byte;
                let abs_end = line_offset + end_byte;
                let mut out =
                    String::with_capacity(text.len() - (abs_end - abs_start) + replacement.len());
                out.push_str(&text[..abs_start]);
                out.push_str(replacement);
                out.push_str(&text[abs_end..]);
                return Ok(out);
            }
        }
        line_offset += raw_line.len();
    }
    Err(format!("regex_replace pattern '{pattern}' did not match"))
}

fn parse_table_or_array(val: &TomlValue) -> Option<Vec<&BTreeMap<String, TomlValue>>> {
    match val {
        TomlValue::Table(t) => Some(vec![t]),
        TomlValue::Array(arr) => {
            let tables: Vec<&BTreeMap<String, TomlValue>> =
                arr.iter().filter_map(TomlValue::as_table).collect();
            (tables.len() == arr.len() && !tables.is_empty()).then_some(tables)
        }
        _ => None,
    }
}

fn parse_bite_fault(tbl: &BTreeMap<String, TomlValue>) -> Option<BiteFault> {
    if let Some(w) = tbl.get("write").and_then(TomlValue::as_table) {
        let path = w.get("path").and_then(TomlValue::as_str)?.to_owned();
        let content = match w.get("content") {
            Some(TomlValue::Str(s)) => s.clone(),
            Some(v) => v.as_string_list()?.join(""),
            None => return None,
        };
        return Some(BiteFault::Write { path, content });
    }
    if let Some(r) = tbl.get("replace") {
        let mut swaps = Vec::new();
        for entry in parse_table_or_array(r)? {
            let path = entry.get("path").and_then(TomlValue::as_str)?.to_owned();
            let old = entry.get("old").and_then(TomlValue::as_str)?.to_owned();
            let new = entry.get("new").and_then(TomlValue::as_str)?.to_owned();
            swaps.push((path, old, new));
        }
        return Some(BiteFault::Replace(swaps));
    }
    if let Some(rx_val) = tbl.get("regex_replace") {
        let mut swaps = Vec::new();
        for entry in parse_table_or_array(rx_val)? {
            let path = entry.get("path").and_then(TomlValue::as_str)?.to_owned();
            let pattern = entry.get("pattern").and_then(TomlValue::as_str)?.to_owned();
            let replacement = entry
                .get("replacement")
                .and_then(TomlValue::as_str)?
                .to_owned();
            let _ = compile_mini_regex(&pattern)?;
            swaps.push((path, pattern, replacement));
        }
        return Some(BiteFault::RegexReplace(swaps));
    }
    if let Some(jp_val) = tbl.get("json_pointer") {
        let mut edits = Vec::new();
        for entry in parse_table_or_array(jp_val)? {
            let path = entry.get("path").and_then(TomlValue::as_str)?.to_owned();
            let pointer = entry.get("pointer").and_then(TomlValue::as_str)?.to_owned();
            if !pointer.is_empty() && !pointer.starts_with('/') {
                return None;
            }
            let value = toml_to_json_value(entry.get("value")?);
            edits.push((path, pointer, value));
        }
        return Some(BiteFault::JsonPointer(edits));
    }
    if let Some(rm) = tbl.get("remove").and_then(TomlValue::as_string_list)
        && !rm.is_empty()
    {
        return Some(BiteFault::Remove(rm));
    }
    if let Some(p) = tbl.get("patch").and_then(TomlValue::as_str) {
        return Some(BiteFault::Patch(p.to_owned()));
    }
    None
}

#[allow(clippy::needless_pass_by_value)]
fn io_err(err: std::io::Error) -> String {
    err.to_string()
}

fn parse_bite_setup(
    label: &str,
    parsed: &BTreeMap<String, TomlValue>,
) -> Result<Vec<String>, String> {
    let Some(val) = parsed.get("setup") else {
        return Ok(Vec::new());
    };
    let Some(cmds) = val.as_string_list() else {
        return Err(format!(
            "{label}: setup must be an array of non-empty strings"
        ));
    };
    if cmds.iter().any(|cmd| cmd.trim().is_empty()) {
        return Err(format!(
            "{label}: setup must be an array of non-empty strings"
        ));
    }
    Ok(cmds)
}

fn parse_bites_manifest_text(label: &str, text: &str, out: &mut BitesConfig) -> Result<(), String> {
    let parsed = parse_toml(text).map_err(|e| format!("{label}: {e}"))?;
    out.setup.extend(parse_bite_setup(label, &parsed)?);
    let Some(items) = parsed.get("bite").and_then(TomlValue::as_array) else {
        return Ok(());
    };
    for item in items {
        let Some(tbl) = item.as_table() else {
            continue;
        };
        let gate = tbl
            .get("gate")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let name = tbl
            .get("name")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .to_owned();
        let Some(fault) = parse_bite_fault(tbl) else {
            return Err(format!("bite '{name}' is missing a valid fault"));
        };
        let stage = tbl
            .get("stage")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        let commit = tbl
            .get("commit")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        if stage && commit {
            return Err(format!("bite '{name}' cannot set both stage and commit"));
        }
        let alone = tbl
            .get("alone")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        out.bites.push(BiteSpec {
            gate,
            name,
            expect: parse_bite_expect(tbl),
            forbid: tbl
                .get("forbid")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
            args: tbl
                .get("args")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
            reads: tbl
                .get("reads")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default(),
            allow_crash: tbl
                .get("allow_crash")
                .and_then(TomlValue::as_bool)
                .unwrap_or(false),
            stage,
            commit,
            alone,
            fault,
        });
    }
    Ok(())
}

#[allow(clippy::missing_errors_doc)]
pub fn list_bites_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut files = Vec::new();
    let main_path = root.join("quality/bites.toml");
    if main_path.is_file() {
        files.push((String::from("quality/bites.toml"), main_path));
    }
    let dir_path = root.join("quality/bites.d");
    if dir_path.is_dir() {
        let mut fragments: Vec<PathBuf> = fs::read_dir(&dir_path)
            .map_err(io_err)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        fragments.sort();
        for frag in fragments {
            let label = frag
                .strip_prefix(root)
                .unwrap_or(&frag)
                .to_string_lossy()
                .replace('\\', "/");
            files.push((label, frag));
        }
    }
    Ok(files)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_bites_config(root: &Path) -> Result<BitesConfig, String> {
    let mut cfg = BitesConfig::default();
    for (label, path) in list_bites_files(root)? {
        let text = fs::read_to_string(&path).map_err(io_err)?;
        parse_bites_manifest_text(&label, &text, &mut cfg)?;
    }
    Ok(cfg)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_bites(root: &Path) -> Result<Vec<BiteSpec>, String> {
    load_bites_config(root).map(|cfg| cfg.bites)
}

fn posix_shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn resolve_bite_cargo_target_with(
    root: &Path,
    sandbox: &Path,
    slot: usize,
    env_target: Option<&OsStr>,
) -> (PathBuf, bool) {
    let slot_name = format!("slot-{slot}");
    if let Some(val) = env_target.filter(|v| !v.is_empty()) {
        let base = PathBuf::from(val);
        let abs = fs::canonicalize(&base).unwrap_or(base);
        return (abs.join(".ratchet-bite").join(&slot_name), true);
    }
    let root_target = root.join("target");
    if root_target.is_dir() {
        let abs = fs::canonicalize(&root_target).unwrap_or(root_target);
        return (abs.join(".ratchet-bite").join(&slot_name), true);
    }
    (
        sandbox
            .join("target")
            .join(".ratchet-bite")
            .join(&slot_name),
        false,
    )
}

fn resolve_bite_cargo_target(
    root: &Path,
    sandbox: &Path,
    slot: usize,
    ephemeral: bool,
) -> (PathBuf, bool) {
    if ephemeral {
        return (sandbox.join("target"), false);
    }
    let env_val = std::env::var_os("CARGO_TARGET_DIR");
    resolve_bite_cargo_target_with(root, sandbox, slot, env_val.as_deref())
}

fn is_cargo_meta_path(path: &str) -> bool {
    path.split('/')
        .any(|seg| matches!(seg, "Cargo.toml" | "Cargo.lock" | "build.rs" | ".cargo"))
}

fn fault_scrub_scope(fault: &BiteFault) -> (Vec<String>, bool) {
    let raw: Vec<&str> = match fault {
        BiteFault::Write { path, .. } => vec![path.as_str()],
        BiteFault::Replace(swaps) | BiteFault::RegexReplace(swaps) => {
            swaps.iter().map(|(p, _, _)| p.as_str()).collect()
        }
        BiteFault::JsonPointer(edits) => edits.iter().map(|(p, _, _)| p.as_str()).collect(),
        BiteFault::Remove(paths) => paths.iter().map(String::as_str).collect(),
        BiteFault::Patch(_) => return (Vec::new(), true),
    };
    let mutated: Vec<String> = raw
        .into_iter()
        .map(|p| p.trim_start_matches("./").replace('\\', "/"))
        .collect();
    let full_workspace = mutated.iter().any(|p| is_cargo_meta_path(p));
    (mutated, full_workspace)
}

fn extract_cargo_dep_hash(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_suffix(".d")?;
    let (_, hash) = stem.rsplit_once('-')?;
    (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

fn sandbox_dep_prefixes(sandbox: Option<&Path>) -> Vec<String> {
    let Some(sb) = sandbox else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let raw = sb
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    if !raw.is_empty() {
        out.push(raw);
    }
    if let Ok(canon) = fs::canonicalize(sb) {
        let norm = canon
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn normalize_dep_token(raw: &str, sandbox_prefixes: &[String]) -> String {
    let norm = raw.replace('\\', "/");
    for prefix in sandbox_prefixes {
        if let Some(rest) = norm.strip_prefix(prefix.as_str())
            && let Some(rel) = rest.strip_prefix('/')
        {
            return rel.trim_start_matches("./").to_owned();
        }
    }
    norm.trim_start_matches("./").to_owned()
}

fn dep_file_matches_sandbox_fault(
    text: &str,
    sandbox_prefixes: &[String],
    mutated: &[String],
    full_workspace: bool,
) -> bool {
    for line in text.lines() {
        let Some((_, rhs)) = line.split_once(':') else {
            continue;
        };
        for raw in rhs.split_whitespace() {
            let dep = normalize_dep_token(raw, sandbox_prefixes);
            if dep.starts_with('/') {
                continue;
            }
            if full_workspace || mutated.iter().any(|m| m == &dep || glob_matches(m, &dep)) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
fn dep_file_matches_fault(text: &str, mutated: &[String], full_workspace: bool) -> bool {
    dep_file_matches_sandbox_fault(text, &[], mutated, full_workspace)
}

fn scrub_cargo_profile_dir(
    profile_dir: &Path,
    sandbox_prefixes: &[String],
    mutated: &[String],
    full_workspace: bool,
) {
    let deps_dir = profile_dir.join("deps");
    let Ok(entries) = fs::read_dir(&deps_dir) else {
        return;
    };
    let mut hashes = BTreeSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Some(hash) = extract_cargo_dep_hash(&name_str) else {
            continue;
        };
        if let Ok(text) = fs::read_to_string(entry.path())
            && dep_file_matches_sandbox_fault(&text, sandbox_prefixes, mutated, full_workspace)
        {
            hashes.insert(hash.to_owned());
        }
    }
    if hashes.is_empty() {
        return;
    }
    let suffixes: Vec<String> = hashes.iter().map(|h| format!("-{h}")).collect();
    for entry in fs::read_dir(&deps_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if suffixes.iter().any(|s| name_str.contains(s.as_str())) {
            let _ = fs::remove_file(entry.path());
        }
    }
    let fp_dir = profile_dir.join(".fingerprint");
    for entry in fs::read_dir(&fp_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if suffixes.iter().any(|s| name_str.ends_with(s.as_str())) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn scrub_cargo_target_artifacts_in_sandbox(
    target_dir: &Path,
    sandbox: Option<&Path>,
    fault: &BiteFault,
) {
    let Ok(profiles) = fs::read_dir(target_dir) else {
        return;
    };
    let prefixes = sandbox_dep_prefixes(sandbox);
    let (mutated, full_workspace) = fault_scrub_scope(fault);
    for entry in profiles.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scrub_cargo_profile_dir(&path, &prefixes, &mutated, full_workspace);
        }
    }
}

#[cfg(test)]
fn scrub_cargo_target_artifacts(target_dir: &Path, fault: &BiteFault) {
    scrub_cargo_target_artifacts_in_sandbox(target_dir, None, fault);
}

fn build_bite_shell_command(cargo_target: &Path, gate_command: &str, args: &[String]) -> String {
    let mut cmd = String::from(
        "export RATCHET_BITING=1; export npm_config_verify_deps_before_run=false; unset SHARD SHARDS VIRTUAL_ENV RATCHET_RUN; ",
    );
    let quoted_target = posix_shell_quote(&cargo_target.to_string_lossy());
    let _ = write!(cmd, "export CARGO_TARGET_DIR={quoted_target}; ");
    cmd.push_str(gate_command);
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&posix_shell_quote(arg));
    }
    cmd
}

const SLOT_ORIGIN_MARKER: &str = ".ratchet-slot-origin";

fn should_skip_sandbox_entry(rel: &str, name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | ".venv" | "venv" | "node_modules" | SLOT_ORIGIN_MARKER
    ) || matches!(rel, ".ratchet/ratchetd.sock" | ".ratchet/ratchetd.pid")
        || (rel.starts_with(".ratchet/")
            && Path::new(name).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("lock") || ext.eq_ignore_ascii_case("jsonl")
            }))
}

fn remove_any_path(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_dir() {
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

fn sync_tree_rel(root: &Path, src: &Path, dst: &Path) -> Result<(), String> {
    if !dst.is_dir() {
        remove_any_path(dst);
    }
    fs::create_dir_all(dst).map_err(io_err)?;
    let entries = fs::read_dir(src).map_err(io_err)?;
    let mut keep_names = BTreeSet::new();
    let mut pairs = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy().into_owned();
        let from = entry.path();
        let rel = from
            .strip_prefix(root)
            .unwrap_or(&from)
            .to_string_lossy()
            .replace('\\', "/");
        if should_skip_sandbox_entry(&rel, &name) {
            continue;
        }
        keep_names.insert(name);
        pairs.push((from, dst.join(&file_name)));
    }
    for existing in fs::read_dir(dst).into_iter().flatten().flatten() {
        let file_name = existing.file_name();
        let name = file_name.to_string_lossy();
        let path = existing.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if !keep_names.contains(name.as_ref()) && !should_skip_sandbox_entry(&rel, &name) {
            remove_any_path(&path);
        }
    }
    for (from, to) in pairs {
        let meta = fs::symlink_metadata(&from).map_err(io_err)?;
        let ft = meta.file_type();
        if ft.is_dir() {
            sync_tree_rel(root, &from, &to)?;
        } else if ft.is_file() {
            let same = fs::symlink_metadata(&to)
                .ok()
                .filter(|m| m.file_type().is_file() && m.len() == meta.len())
                .and_then(|_| fs::read(&from).ok().zip(fs::read(&to).ok()))
                .is_some_and(|(a, b)| a == b);
            if !same {
                remove_any_path(&to);
                fs::copy(&from, &to).map_err(io_err)?;
            }
        } else if ft.is_symlink() {
            #[cfg(unix)]
            {
                let target = fs::read_link(&from).map_err(io_err)?;
                ensure_unix_symlink(&target, &to);
            }
        } else {
            remove_any_path(&to);
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    sync_tree_rel(src, src, dst)
}

#[cfg(unix)]
fn ensure_unix_symlink(target: &Path, to: &Path) {
    if fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink())
        && fs::read_link(to).ok().as_deref() == Some(target)
    {
        return;
    }
    remove_any_path(to);
    let _ = std::os::unix::fs::symlink(target, to);
}

#[cfg(unix)]
fn copy_regular_overwrite(from: &Path, to: &Path) {
    remove_any_path(to);
    let _ = fs::copy(from, to);
}

#[cfg(unix)]
fn copy_isolated_bin_dir(src_dir: &Path, dst_dir: &Path) {
    let _ = fs::create_dir_all(dst_dir);
    for entry in fs::read_dir(src_dir).into_iter().flatten().flatten() {
        let from = src_dir.join(entry.file_name());
        let to = dst_dir.join(entry.file_name());
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            let _ = fs::read_link(&from).map(|target| ensure_unix_symlink(&target, &to));
        } else {
            copy_regular_overwrite(&from, &to);
        }
    }
}

#[cfg(unix)]
fn isolate_pnpm_dir(src_dir: &Path, dst_dir: &Path) {
    let _ = fs::create_dir_all(dst_dir);
    for entry in fs::read_dir(src_dir).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let from = src_dir.join(&file_name);
        let to = dst_dir.join(&file_name);
        let ft = entry.file_type().ok();
        if file_name == "node_modules" && ft.is_some_and(|t| t.is_dir()) {
            link_dir_entries(from, &to, true);
        } else if ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn link_dir_entries(src_dir: PathBuf, dst_dir: &Path, recurse_scoped: bool) {
    let abs_src = fs::canonicalize(&src_dir).unwrap_or(src_dir);
    if !dst_dir.is_dir() {
        remove_any_path(dst_dir);
    }
    let _ = fs::create_dir_all(dst_dir);
    for entry in fs::read_dir(&abs_src).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let from = abs_src.join(&file_name);
        let to = dst_dir.join(&file_name);
        let ft = entry.file_type().ok();
        if recurse_scoped && name == ".bin" && ft.is_some_and(|t| t.is_dir()) {
            copy_isolated_bin_dir(&from, &to);
        } else if recurse_scoped && name == ".pnpm" && ft.is_some_and(|t| t.is_dir()) {
            isolate_pnpm_dir(&from, &to);
        } else if recurse_scoped && name.starts_with('.') && ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
        } else if recurse_scoped && name.starts_with('@') && ft.is_some_and(|t| t.is_dir()) {
            link_dir_entries(from, &to, false);
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn file_starts_with_shebang(path: &Path) -> bool {
    let mut buf = [0u8; 2];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok_and(|()| buf == *b"#!")
}

#[cfg(unix)]
fn rewrite_venv_shebang(
    bytes: &[u8],
    src_raw: &str,
    src_abs: &str,
    dst_abs: &str,
) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"#!") {
        return None;
    }
    let split = bytes
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(bytes.len());
    let first_line = std::str::from_utf8(&bytes[..split]).ok()?;
    let rewritten = if first_line.contains(src_abs) {
        first_line.replacen(src_abs, dst_abs, 1)
    } else if first_line.contains(src_raw) {
        first_line.replacen(src_raw, dst_abs, 1)
    } else {
        return None;
    };
    let mut out = Vec::with_capacity(rewritten.len() + bytes.len() - split);
    out.extend_from_slice(rewritten.as_bytes());
    out.extend_from_slice(&bytes[split..]);
    Some(out)
}

#[cfg(unix)]
fn copy_venv_bin_file(from: &Path, to: &Path, src_raw: &str, src_abs: &str, dst_abs: &str) {
    copy_regular_overwrite(from, to);
    if file_starts_with_shebang(from) {
        let rewritten = fs::read(from)
            .ok()
            .and_then(|bytes| rewrite_venv_shebang(&bytes, src_raw, src_abs, dst_abs));
        if let Some(updated) = rewritten {
            let _ = fs::write(to, updated);
        }
    }
}

#[cfg(unix)]
fn isolate_venv_bin(src_bin: &Path, dst_bin: &Path, src_raw: &str, src_abs: &str, dst_abs: &str) {
    let _ = fs::create_dir_all(dst_bin);
    for entry in fs::read_dir(src_bin).into_iter().flatten().flatten() {
        let from = src_bin.join(entry.file_name());
        let to = dst_bin.join(entry.file_name());
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            let _ = fs::read_link(&from).map(|target| ensure_unix_symlink(&target, &to));
        } else {
            copy_venv_bin_file(&from, &to, src_raw, src_abs, dst_abs);
        }
    }
}

#[cfg(unix)]
fn rewrite_repo_paths_in_file(path: &Path, repo_raw: &str, repo_abs: &str, sandbox_abs: &str) {
    if let Ok(text) = fs::read_to_string(path) {
        let updated = text
            .replace(repo_abs, sandbox_abs)
            .replace(repo_raw, sandbox_abs);
        if updated != text {
            let _ = fs::write(path, updated);
        }
    }
}

#[cfg(unix)]
fn isolate_site_packages(
    src_sp: &Path,
    dst_sp: &Path,
    repo_raw: &str,
    repo_abs: &str,
    sandbox_abs: &str,
) {
    let _ = fs::create_dir_all(dst_sp);
    for entry in fs::read_dir(src_sp).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let from = src_sp.join(&file_name);
        let to = dst_sp.join(&file_name);
        let ft = entry.file_type().ok();
        if ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
            if Path::new(&file_name).extension().is_some_and(|e| {
                e.eq_ignore_ascii_case("pth") || e.eq_ignore_ascii_case("egg-link")
            }) {
                rewrite_repo_paths_in_file(&to, repo_raw, repo_abs, sandbox_abs);
            }
        } else if ft.is_some_and(|t| t.is_dir())
            && file_name.to_string_lossy().ends_with(".dist-info")
        {
            let _ = copy_tree(&from, &to);
            rewrite_repo_paths_in_file(
                &to.join("direct_url.json"),
                repo_raw,
                repo_abs,
                sandbox_abs,
            );
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn isolate_venv_lib(
    src_lib: &Path,
    dst_lib: &Path,
    repo_raw: &str,
    repo_abs: &str,
    sandbox_abs: &str,
) {
    let _ = fs::create_dir_all(dst_lib);
    for entry in fs::read_dir(src_lib).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let from = src_lib.join(&file_name);
        let to = dst_lib.join(&file_name);
        let is_py_dir =
            entry.file_type().is_ok_and(|ft| ft.is_dir()) && from.join("site-packages").is_dir();
        if is_py_dir {
            let _ = fs::create_dir_all(&to);
            for child in fs::read_dir(&from).into_iter().flatten().flatten() {
                let cname = child.file_name();
                let cfrom = from.join(&cname);
                let cto = to.join(&cname);
                if cname == "site-packages" && child.file_type().is_ok_and(|ft| ft.is_dir()) {
                    isolate_site_packages(&cfrom, &cto, repo_raw, repo_abs, sandbox_abs);
                } else {
                    ensure_unix_symlink(&cfrom, &cto);
                }
            }
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn isolate_sandbox_venv(
    repo_root: &Path,
    sandbox_root: &Path,
    src_venv: PathBuf,
    dst_venv: PathBuf,
) {
    let repo_raw = repo_root.to_string_lossy().into_owned();
    let canon_repo = fs::canonicalize(repo_root).ok();
    let canon_sandbox = fs::canonicalize(sandbox_root).ok();
    let repo_abs = canon_repo.as_deref().unwrap_or(repo_root).to_string_lossy();
    let sandbox_abs = canon_sandbox
        .as_deref()
        .unwrap_or(sandbox_root)
        .to_string_lossy();
    let src_raw = src_venv.to_string_lossy().into_owned();
    let abs_src = fs::canonicalize(&src_venv).unwrap_or(src_venv);
    let _ = fs::create_dir_all(&dst_venv);
    let abs_dst = fs::canonicalize(&dst_venv).unwrap_or(dst_venv);
    let src_abs = abs_src.to_string_lossy();
    let dst_abs = abs_dst.to_string_lossy();
    for entry in fs::read_dir(&abs_src).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let from = abs_src.join(&file_name);
        let to = abs_dst.join(&file_name);
        let ft = entry.file_type().ok();
        if ft.is_some_and(|t| t.is_symlink()) {
            let _ = fs::read_link(&from).map(|target| ensure_unix_symlink(&target, &to));
        } else if ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
        } else if matches!(name.as_ref(), "bin" | "Scripts") && ft.is_some_and(|t| t.is_dir()) {
            isolate_venv_bin(&from, &to, &src_raw, &src_abs, &dst_abs);
        } else if matches!(name.as_ref(), "lib" | "lib64") && ft.is_some_and(|t| t.is_dir()) {
            isolate_venv_lib(&from, &to, &repo_raw, &repo_abs, &sandbox_abs);
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

fn link_sandbox_env_dirs(root: &Path, sandbox: &Path) {
    #[cfg(unix)]
    {
        let src_nm = root.join("node_modules");
        if src_nm.is_dir() {
            link_dir_entries(src_nm, &sandbox.join("node_modules"), true);
        }
        for dir_name in [".venv", "venv"] {
            let src = root.join(dir_name);
            if src.is_dir() {
                isolate_sandbox_venv(root, sandbox, src, sandbox.join(dir_name));
            }
        }
    }
}

fn run_sandbox_git(sandbox: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(args)
        .output()
        .map_err(io_err)?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(format!("git {} failed: {}", args.join(" "), stderr.trim()))
}

fn append_sandbox_git_excludes(sandbox: &Path) -> Result<(), String> {
    let info_dir = sandbox.join(".git/info");
    fs::create_dir_all(&info_dir).map_err(io_err)?;
    let exclude = info_dir.join("exclude");
    let mut text = fs::read_to_string(&exclude).unwrap_or_default();
    if !text.contains(SLOT_ORIGIN_MARKER) {
        text.push_str("\nnode_modules\n.venv\nvenv\ntarget\n.ratchet-slot-origin\n");
        fs::write(&exclude, text).map_err(io_err)?;
    }
    Ok(())
}

fn git_head_oid(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn hash_root_tree_meta(root: &Path, dir: &Path, buf: &mut Vec<u8>) {
    let mut items: Vec<(PathBuf, fs::Metadata)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            fs::symlink_metadata(&p).ok().map(|m| (p, m))
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, meta) in items {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if should_skip_sandbox_entry(&rel, &name) {
            continue;
        }
        let ft = meta.file_type();
        if ft.is_dir() {
            buf.extend_from_slice(b"D:");
            buf.extend_from_slice(rel.as_bytes());
            buf.push(0);
            hash_root_tree_meta(root, &path, buf);
        } else if ft.is_file() {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0u128, |d| d.as_nanos());
            buf.extend_from_slice(b"F:");
            buf.extend_from_slice(rel.as_bytes());
            buf.push(b':');
            buf.extend_from_slice(&meta.len().to_le_bytes());
            buf.extend_from_slice(&mtime_ns.to_le_bytes());
        } else if ft.is_symlink() {
            buf.extend_from_slice(b"L:");
            buf.extend_from_slice(rel.as_bytes());
            let _ = fs::read_link(&path)
                .map(|target| buf.extend_from_slice(target.to_string_lossy().as_bytes()));
            buf.push(0);
        }
    }
}

fn compute_root_slot_stamp(root: &Path) -> String {
    let mut buf = Vec::with_capacity(4096);
    if let Some(oid) = git_head_oid(root) {
        buf.extend_from_slice(b"HEAD:");
        buf.extend_from_slice(oid.as_bytes());
        buf.push(b'\n');
    }
    hash_root_tree_meta(root, root, &mut buf);
    sha256_hex(&buf)
}

fn canonicalize_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn bite_repo_hash(root: &Path) -> String {
    let key_path = crate::workspace::resolve_git_common_dir(root)
        .unwrap_or_else(|| canonicalize_or_self(root));
    let digest = sha256_hex(key_path.to_string_lossy().as_bytes());
    digest[..16].to_owned()
}

static SLOT_LOCK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct BiteSlotLease {
    path: PathBuf,
    lock_path: Option<PathBuf>,
    lock_owner: Option<String>,
    ephemeral: bool,
}

impl Drop for BiteSlotLease {
    fn drop(&mut self) {
        if let (Some(lp), Some(owner)) = (&self.lock_path, &self.lock_owner)
            && fs::read_to_string(lp).ok().as_deref() == Some(owner.as_str())
        {
            let _ = fs::remove_file(lp);
        }
        if self.ephemeral {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn is_stale_slot_lock(lock_path: &Path) -> bool {
    if crate::fleet::pid_file_is_alive(lock_path) {
        return false;
    }
    if let Ok(meta) = fs::metadata(lock_path)
        && meta.len() == 0
        && meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < std::time::Duration::from_secs(5))
    {
        return false;
    }
    true
}

fn try_lock_slot_file(lock_path: &Path) -> Option<String> {
    let seq = SLOT_LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    let owner = format!("{} {seq}\n", std::process::id());
    let tmp = lock_path.with_extension(format!("lock.tmp.{}.{seq}", std::process::id()));
    if fs::write(&tmp, &owner).is_err() {
        return None;
    }
    let mut acquired = fs::hard_link(&tmp, lock_path).is_ok();
    if !acquired && is_stale_slot_lock(lock_path) {
        let _ = fs::remove_file(lock_path);
        acquired = fs::hard_link(&tmp, lock_path).is_ok();
    }
    let _ = fs::remove_file(&tmp);
    acquired.then_some(owner)
}

fn prune_dead_origin_bite_slots() {
    let temp = std::env::temp_dir();
    for entry in fs::read_dir(&temp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("ratchet-bite-slot-")
            || Path::new(name_str.as_ref())
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        {
            continue;
        }
        let slot_dir = entry.path();
        let lock_path = temp.join(format!("{name_str}.lock"));
        if crate::fleet::pid_file_is_alive(&lock_path) {
            continue;
        }
        let origin_dead = fs::read_to_string(slot_dir.join(SLOT_ORIGIN_MARKER))
            .ok()
            .map(|s| s.trim().to_owned())
            .is_some_and(|o| !o.is_empty() && !Path::new(&o).exists());
        if origin_dead {
            let _ = fs::remove_file(&lock_path);
            let _ = fs::remove_dir_all(&slot_dir);
        }
    }
}

fn acquire_bite_slot(root: &Path, slot: usize) -> BiteSlotLease {
    let (slot_dir, lock_path) =
        if let Some(common_dir) = crate::workspace::resolve_git_common_dir(root) {
            let slots_root = common_dir.join("ratchet-bite-slots");
            let _ = fs::create_dir_all(&slots_root);
            (
                slots_root.join(format!("slot-{slot}")),
                slots_root.join(format!("slot-{slot}.lock")),
            )
        } else {
            let temp = std::env::temp_dir();
            let repo_hash = bite_repo_hash(root);
            (
                temp.join(format!("ratchet-bite-slot-{repo_hash}-{slot}")),
                temp.join(format!("ratchet-bite-slot-{repo_hash}-{slot}.lock")),
            )
        };
    if let Some(owner) = try_lock_slot_file(&lock_path) {
        let _ = fs::create_dir_all(&slot_dir);
        let canon = canonicalize_or_self(root);
        let _ = fs::write(
            slot_dir.join(SLOT_ORIGIN_MARKER),
            format!("{}\n", canon.display()),
        );
        return BiteSlotLease {
            path: slot_dir,
            lock_path: Some(lock_path),
            lock_owner: Some(owner),
            ephemeral: false,
        };
    }
    BiteSlotLease {
        path: make_temp_sandbox(&format!("ephemeral-{slot}")),
        lock_path: None,
        lock_owner: None,
        ephemeral: true,
    }
}

fn reset_git_bite_slot(sandbox: &Path) -> Result<(), String> {
    for args in [
        &[
            "checkout",
            "-q",
            "-f",
            "-B",
            "bite-fault",
            "refs/ratchet/base",
        ][..],
        &[
            "clean",
            "-ffdx",
            "-q",
            "-e",
            "node_modules",
            "-e",
            ".venv",
            "-e",
            "venv",
            "-e",
            "target",
            "-e",
            SLOT_ORIGIN_MARKER,
        ],
        &["branch", "-f", "main", "refs/ratchet/base"],
        &[
            "update-ref",
            "refs/remotes/origin/main",
            "refs/ratchet/base",
        ],
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    ] {
        run_sandbox_git(sandbox, args)?;
    }
    Ok(())
}

fn ensure_slot_git_base(
    root: &Path,
    common_dir: &Path,
    sandbox: &Path,
    head_oid: &str,
    root_stamp: &str,
) -> Result<(), String> {
    let stamp_file = sandbox.join(".git/ratchet-base-stamp");
    let has_base_ref = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(["rev-parse", "--verify", "--quiet", "refs/ratchet/base"])
        .output()
        .is_ok_and(|o| o.status.success());
    if has_base_ref && fs::read_to_string(&stamp_file).ok().as_deref() == Some(root_stamp) {
        return Ok(());
    }
    if !sandbox.join(".git/HEAD").is_file() {
        fs::create_dir_all(sandbox).map_err(io_err)?;
        run_sandbox_git(sandbox, &["init", "-q", "-b", "main"])?;
        for args in [
            &["config", "user.email", "bite@example.invalid"][..],
            &["config", "user.name", "bite"],
        ] {
            run_sandbox_git(sandbox, args)?;
        }
    }
    append_sandbox_git_excludes(sandbox)?;
    let abs_common = canonicalize_or_self(common_dir);
    let info_dir = sandbox.join(".git/objects/info");
    fs::create_dir_all(&info_dir).map_err(io_err)?;
    fs::write(
        info_dir.join("alternates"),
        format!("{}\n", abs_common.join("objects").display()),
    )
    .map_err(io_err)?;
    for args in [
        &["checkout", "-q", "-f", "-B", "bite-base", head_oid][..],
        &[
            "clean",
            "-ffdx",
            "-q",
            "-e",
            "node_modules",
            "-e",
            ".venv",
            "-e",
            "venv",
            "-e",
            "target",
            "-e",
            SLOT_ORIGIN_MARKER,
        ],
    ] {
        run_sandbox_git(sandbox, args)?;
    }
    copy_tree(root, sandbox)?;
    let status = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(["status", "--porcelain"])
        .output()
        .map_err(io_err)?;
    if !status.stdout.is_empty() {
        for args in [
            &["add", "-A"][..],
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "--no-gpg-sign",
                "-m",
                "bite-base",
            ],
        ] {
            run_sandbox_git(sandbox, args)?;
        }
    }
    run_sandbox_git(sandbox, &["update-ref", "refs/ratchet/base", "HEAD"])?;
    let _ = fs::write(&stamp_file, root_stamp);
    Ok(())
}

fn init_sandbox_git(sandbox: &Path) -> Result<(), String> {
    run_sandbox_git(sandbox, &["init", "-q", "-b", "main"])?;
    append_sandbox_git_excludes(sandbox)?;
    for args in [
        &["config", "user.email", "bite@example.invalid"][..],
        &["config", "user.name", "bite"],
        &["add", "-A"],
        &[
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "--no-gpg-sign",
            "-m",
            "bite-base",
        ],
        &["checkout", "-q", "-b", "bite-fault"],
    ] {
        run_sandbox_git(sandbox, args)?;
    }
    Ok(())
}

fn prepare_bite_sandbox(root: &Path, sandbox: &Path, root_stamp: &str) -> Result<(), String> {
    if let Some(dirs) = git_dirs(root) {
        if let Some(head_oid) = git_head_oid(root) {
            ensure_slot_git_base(root, &dirs.common_dir, sandbox, &head_oid, root_stamp)?;
            reset_git_bite_slot(sandbox)?;
        } else {
            let _ = fs::remove_dir_all(sandbox.join(".git"));
            copy_tree(root, sandbox)?;
            init_sandbox_git(sandbox)?;
        }
    } else {
        if sandbox.join(".git").exists() {
            let _ = fs::remove_dir_all(sandbox.join(".git"));
        }
        copy_tree(root, sandbox)?;
    }
    link_sandbox_env_dirs(root, sandbox);
    Ok(())
}

fn run_bite_setup(
    cargo_target: &Path,
    sandbox: &Path,
    setup: &[String],
    executor: &dyn CommandExecutor,
) -> Result<(), String> {
    for setup_cmd in setup {
        let shell_cmd = build_bite_shell_command(cargo_target, setup_cmd, &[]);
        let res = executor.run_shell(&shell_cmd, sandbox);
        if res.exit_code != 0 {
            let combined = format!("{}\n{}", res.stdout, res.stderr);
            let tail = format_bite_output_tail(&combined);
            return Err(format!(
                "setup command '{setup_cmd}' failed with exit code {}{tail}",
                res.exit_code
            ));
        }
    }
    Ok(())
}

fn plant_bite_fault(sandbox: &Path, bite: &BiteSpec) -> Result<(), String> {
    apply_fault(sandbox, &bite.fault)?;
    if (bite.stage || bite.commit) && sandbox.join(".git").exists() {
        run_sandbox_git(sandbox, &["add", "-A"])?;
    }
    if bite.commit && sandbox.join(".git").exists() {
        let msg = format!("test(bite): {}", bite.name);
        let commit_args = [
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "--no-gpg-sign",
            "-m",
            &msg,
        ];
        run_sandbox_git(sandbox, &commit_args)?;
    }
    Ok(())
}

fn collect_sandbox_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut items: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(io_err)?
        .flatten()
        .map(|e| e.path())
        .collect();
    items.sort();
    for path in items {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if matches!(
            name.as_str(),
            ".git" | "node_modules" | ".venv" | "venv" | "target" | SLOT_ORIGIN_MARKER
        ) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(io_err)?;
        if meta.file_type().is_dir() {
            collect_sandbox_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn protected_remove_dirs(sandbox: &Path, patterns: &[String]) -> BTreeSet<PathBuf> {
    let mut protected = BTreeSet::new();
    for pat in patterns {
        let norm = pat.trim_start_matches("./").trim_end_matches('/');
        let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        let prefix_len = parts
            .iter()
            .position(|part| part.contains(['*', '?', '[']))
            .unwrap_or(parts.len().saturating_sub(1));
        let mut cur = sandbox.to_path_buf();
        for part in &parts[..prefix_len] {
            cur.push(part);
            protected.insert(cur.clone());
        }
    }
    protected
}

fn prune_empty_parents(sandbox: &Path, file: &Path, protected: &BTreeSet<PathBuf>) {
    let mut cur = file.parent();
    while let Some(dir) = cur {
        if dir == sandbox || protected.contains(dir) || fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn unescape_json_pointer_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn mutate_json_pointer_tokens(
    cur: &mut JsonValue,
    tokens: &[String],
    pointer: &str,
    value: JsonValue,
) -> Result<(), String> {
    let Some((head, tail)) = tokens.split_first() else {
        *cur = value;
        return Ok(());
    };
    match cur {
        JsonValue::Object(entries) => {
            let Some((_, child)) = entries.iter_mut().rev().find(|(k, _)| k == head) else {
                return Err(format!("JSON pointer '{pointer}' missing key '{head}'"));
            };
            mutate_json_pointer_tokens(child, tail, pointer, value)
        }
        JsonValue::Array(items) => {
            let idx = head
                .parse::<usize>()
                .map_err(|_| format!("JSON pointer '{pointer}' invalid array index '{head}'"))?;
            let Some(child) = items.get_mut(idx) else {
                return Err(format!(
                    "JSON pointer '{pointer}' array index {idx} out of bounds"
                ));
            };
            mutate_json_pointer_tokens(child, tail, pointer, value)
        }
        _ => Err(format!(
            "JSON pointer '{pointer}' cannot traverse scalar at '{head}'"
        )),
    }
}

fn mutate_json_pointer(doc: &mut JsonValue, pointer: &str, value: JsonValue) -> Result<(), String> {
    if pointer.is_empty() {
        *doc = value;
        return Ok(());
    }
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(format!(
            "invalid JSON pointer '{pointer}': must start with '/'"
        ));
    };
    let tokens: Vec<String> = rest.split('/').map(unescape_json_pointer_token).collect();
    mutate_json_pointer_tokens(doc, &tokens, pointer, value)
}

fn apply_fault(sandbox: &Path, fault: &BiteFault) -> Result<(), String> {
    match fault {
        BiteFault::Write { path, content } => {
            let target = sandbox.join(path);
            let parent = target.parent().unwrap_or(sandbox);
            fs::create_dir_all(parent).map_err(io_err)?;
            fs::write(&target, content).map_err(io_err)?;
            if sandbox.join(".git").exists() {
                run_sandbox_git(sandbox, &["add", "-N", "-f", "--", path])?;
            }
            Ok(())
        }
        BiteFault::Replace(swaps) => {
            for (path, old, new) in swaps {
                let target = sandbox.join(path);
                let text = fs::read_to_string(&target).map_err(io_err)?;
                if !text.contains(old.as_str()) {
                    return Err(format!("replace target not found in {path}"));
                }
                fs::write(&target, text.replacen(old.as_str(), new, 1)).map_err(io_err)?;
            }
            Ok(())
        }
        BiteFault::RegexReplace(swaps) => {
            for (path, pattern, replacement) in swaps {
                let target = sandbox.join(path);
                let text = fs::read_to_string(&target).map_err(io_err)?;
                let updated = mini_regex_replace_first(&text, pattern, replacement)
                    .map_err(|e| format!("{path}: {e}"))?;
                fs::write(&target, updated).map_err(io_err)?;
            }
            Ok(())
        }
        BiteFault::JsonPointer(edits) => {
            for (path, pointer, value) in edits {
                let target = sandbox.join(path);
                let text = fs::read_to_string(&target).map_err(io_err)?;
                let mut doc = parse_json(&text).map_err(|e| format!("{path}: {e}"))?;
                mutate_json_pointer(&mut doc, pointer, value.clone())
                    .map_err(|e| format!("{path}: {e}"))?;
                fs::write(&target, format!("{}\n", doc.to_json())).map_err(io_err)?;
            }
            Ok(())
        }
        BiteFault::Remove(paths) => {
            let mut all_files = Vec::new();
            collect_sandbox_files(sandbox, &mut all_files)?;
            let matched: Vec<PathBuf> = all_files
                .into_iter()
                .filter(|path| {
                    let rel = path
                        .strip_prefix(sandbox)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    paths.iter().any(|pat| {
                        let norm_pat = pat.trim_start_matches("./");
                        norm_pat == rel || glob_matches(norm_pat, &rel)
                    })
                })
                .collect();
            if matched.is_empty() {
                return Err(format!("no file matches {}", paths.join(", ")));
            }
            let protected = protected_remove_dirs(sandbox, paths);
            for file in matched {
                fs::remove_file(&file).map_err(io_err)?;
                prune_empty_parents(sandbox, &file, &protected);
            }
            Ok(())
        }
        BiteFault::Patch(patch_rel) => {
            let patch_path = sandbox.join(patch_rel);
            if !patch_path.is_file() {
                return Err(format!("missing patch file {patch_rel}"));
            }
            if sandbox.join(".git").exists() {
                run_sandbox_git(sandbox, &["apply", "--intent-to-add", patch_rel])?;
            }
            Ok(())
        }
    }
}

fn make_temp_sandbox(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SLOT_LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ratchet-bite-{tag}-{}-{nanos}-{seq}",
        std::process::id()
    ))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BiteOptions {
    pub gates: Vec<String>,
    pub list_only: bool,
    pub changed: bool,
    pub pull_request_gates: bool,
    pub shard: Option<(usize, usize)>,
    pub shard_check: Option<usize>,
    pub timing: Option<PathBuf>,
    pub check_plantable: bool,
    pub jobs: Option<usize>,
    pub limit: Option<usize>,
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_bite_shard(spec: &str) -> Result<(usize, usize), String> {
    let Some((left, right)) = spec.split_once('/') else {
        return Err(format!("invalid --shard '{spec}': expected K/N"));
    };
    let index = left
        .parse::<usize>()
        .map_err(|_| format!("invalid --shard '{spec}': expected K/N"))?;
    let total = right
        .parse::<usize>()
        .map_err(|_| format!("invalid --shard '{spec}': expected K/N"))?;
    if total == 0 || index == 0 || index > total {
        return Err(format!("invalid --shard '{spec}': require 1 <= K <= N"));
    }
    Ok((index, total))
}

fn load_bite_timing_weights(path: &Path) -> BTreeMap<(String, String), u64> {
    let mut out = BTreeMap::new();
    for val in read_jsonl(path) {
        if let (Some(gate), Some(bite), Some(secs)) = (
            val.get("gate").and_then(JsonValue::as_str),
            val.get("bite").and_then(JsonValue::as_str),
            val.get("seconds").and_then(JsonValue::as_f64),
        ) && secs.is_finite()
            && secs > 0.0
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let weight = (secs * 1000.0).max(1.0) as u64;
            out.insert((gate.to_owned(), bite.to_owned()), weight);
        }
    }
    out
}

fn partition_bite_indices(
    bites: &[BiteSpec],
    total: usize,
    weights: &BTreeMap<(String, String), u64>,
) -> Vec<usize> {
    let mut order: Vec<(usize, u64)> = bites
        .iter()
        .enumerate()
        .map(|(idx, b)| {
            let w = weights
                .get(&(b.gate.clone(), b.name.clone()))
                .copied()
                .unwrap_or(1);
            (idx, w)
        })
        .collect();
    order.sort_by_key(|&(idx, w)| (std::cmp::Reverse(w), idx));
    let mut loads = vec![0u64; total];
    let mut assigned = vec![0usize; bites.len()];
    for (idx, w) in order {
        let mut best = 0usize;
        for cand in 1..total {
            if loads[cand] < loads[best] {
                best = cand;
            }
        }
        assigned[idx] = best + 1;
        loads[best] = loads[best].saturating_add(w);
    }
    assigned
}

#[must_use]
pub fn check_bite_shards(
    bites: &[BiteSpec],
    shards: usize,
    timing: Option<&Path>,
) -> (bool, String) {
    if shards == 0 {
        return (
            false,
            String::from("bite: shard-check: need at least 1 shard"),
        );
    }
    let weights = timing.map(load_bite_timing_weights).unwrap_or_default();
    let assigned = partition_bite_indices(bites, shards, &weights);
    let mut count = 0usize;
    for slice in 1..=shards {
        count += assigned.iter().filter(|&&b| b == slice).count();
    }
    (
        count == bites.len(),
        format!(
            "bite: shard-check: green: {} faults partitioned across {shards} slices",
            bites.len()
        ),
    )
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for path in items {
        if path.is_dir() {
            collect_jsonl_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn merge_bite_timings(source_dir: &Path, out: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_jsonl_files(source_dir, &mut files);
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for path in files {
        let raw = fs::read_to_string(&path).map_err(io_err)?;
        for line in raw.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                lines.push(trimmed.to_owned());
            }
        }
    }
    if lines.is_empty() {
        return Ok(String::from("bite: no timing records to merge"));
    }
    let _ = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(fs::create_dir_all);
    fs::write(out, format!("{}\n", lines.join("\n"))).map_err(io_err)?;
    Ok(format!(
        "bite: merged {} timing records into {}",
        lines.len(),
        out.display()
    ))
}

fn collect_changed_paths(root: &Path, executor: &dyn CommandExecutor) -> Vec<String> {
    let diff = executor.run_program("git", &["diff", "--name-only", "HEAD"], root);
    let untracked =
        executor.run_program("git", &["ls-files", "--others", "--exclude-standard"], root);
    let mut paths: Vec<String> = diff
        .stdout
        .lines()
        .chain(untracked.stdout.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if paths.is_empty()
        && let Some(base) = crate::ci_ops::base_commit(root, None)
    {
        let range = format!("{base}...HEAD");
        let branch_diff = executor.run_program("git", &["diff", "--name-only", &range], root);
        paths.extend(
            branch_diff
                .stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned),
        );
    }
    paths
}

fn is_bite_manifest_path(path: &str) -> bool {
    let norm = path.trim_start_matches("./");
    norm == "quality/bites.toml"
        || (norm.starts_with("quality/bites.d/")
            && Path::new(norm).extension().is_some_and(|ext| ext == "toml"))
}

fn is_non_manifest_gate_meta_path(path: &str) -> bool {
    let norm = path.trim_start_matches("./");
    norm == CONFIG_FILENAME
        || norm.starts_with("quality/bites/")
        || norm == "docs/process/binding.md"
        || norm == "justfile"
        || norm.starts_with(".github/workflows/")
}

fn bite_target_paths(fault: &BiteFault) -> Vec<&str> {
    match fault {
        BiteFault::Write { path, .. } => vec![path.as_str()],
        BiteFault::Replace(swaps) | BiteFault::RegexReplace(swaps) => {
            swaps.iter().map(|(p, _, _)| p.as_str()).collect()
        }
        BiteFault::JsonPointer(edits) => edits.iter().map(|(p, _, _)| p.as_str()).collect(),
        BiteFault::Remove(paths) => paths.iter().map(String::as_str).collect(),
        BiteFault::Patch(patch) => vec![patch.as_str()],
    }
}

fn arg_matches_changed_path(arg: &str, changed: &str) -> bool {
    let token = arg.split_once('=').map_or(arg, |(_, rhs)| rhs);
    let trimmed = token.trim_start_matches("./").trim_end_matches('/');
    !trimmed.is_empty()
        && !trimmed.starts_with('-')
        && (trimmed == changed
            || glob_matches(trimmed, changed)
            || changed
                .strip_prefix(trimmed)
                .is_some_and(|rest| rest.starts_with('/')))
}

fn bite_matches_changed_path(bite: &BiteSpec, gate: Option<&GateConfig>, changed: &str) -> bool {
    let norm = changed.trim_start_matches("./");
    gate.is_some_and(|g| g.paths.iter().any(|pat| glob_matches(pat, norm)))
        || bite.reads.iter().any(|pat| glob_matches(pat, norm))
        || bite_target_paths(&bite.fault).into_iter().any(|target| {
            let norm_target = target.trim_start_matches("./");
            norm_target == norm || glob_matches(norm_target, norm)
        })
        || bite
            .args
            .iter()
            .any(|arg| arg_matches_changed_path(arg, norm))
}

fn load_base_bites_from_git(root: &Path) -> Option<BitesConfig> {
    git_dirs(root)?;
    let base_sha = crate::ci_ops::base_commit(root, None)?;
    let mut cfg = BitesConfig::default();
    let mut base_sources: Vec<String> = Vec::new();
    if mr_git_show(root, &base_sha, "quality/bites.toml").is_some() {
        base_sources.push(String::from("quality/bites.toml"));
    }
    let listed = mr_git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            &base_sha,
            "--",
            "quality/bites.d",
        ],
    )
    .unwrap_or_default();
    let mut frags: Vec<&str> = listed
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty() && Path::new(p).extension().is_some_and(|ext| ext == "toml"))
        .collect();
    frags.sort_unstable();
    base_sources.extend(frags.into_iter().map(str::to_owned));
    for rel in &base_sources {
        let raw = mr_git_show(root, &base_sha, rel)?;
        parse_bites_manifest_text(rel, &raw, &mut cfg).ok()?;
    }
    Some(cfg)
}

fn partition_changed_bites(
    config: &RatchetConfig,
    setup: &[String],
    bites: Vec<BiteSpec>,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> (Vec<BiteSpec>, Vec<BiteSpec>) {
    let changed_paths = collect_changed_paths(root, executor);
    if changed_paths.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if changed_paths
        .iter()
        .any(|p| is_non_manifest_gate_meta_path(p))
    {
        return (bites, Vec::new());
    }
    let gate_map: BTreeMap<&str, &GateConfig> =
        config.gates.iter().map(|g| (g.name.as_str(), g)).collect();
    if changed_paths.iter().any(|p| is_bite_manifest_path(p)) {
        let Some(base_cfg) = load_base_bites_from_git(root) else {
            return (bites, Vec::new());
        };
        if base_cfg.setup != setup {
            return (bites, Vec::new());
        }
        let base_bites = base_cfg.bites;
        let non_manifest_paths: Vec<&String> = changed_paths
            .iter()
            .filter(|p| !is_bite_manifest_path(p))
            .collect();
        let mut full_run = Vec::new();
        let mut plantable_only = Vec::new();
        for bite in bites {
            let gate = gate_map.get(bite.gate.as_str()).copied();
            let modified_in_manifest = !base_bites.contains(&bite);
            let matched_code = non_manifest_paths
                .iter()
                .any(|p| bite_matches_changed_path(&bite, gate, p));
            if modified_in_manifest || matched_code {
                full_run.push(bite);
            } else {
                plantable_only.push(bite);
            }
        }
        return (full_run, plantable_only);
    }
    let full_run = bites
        .into_iter()
        .filter(|bite| {
            let gate = gate_map.get(bite.gate.as_str()).copied();
            changed_paths
                .iter()
                .any(|path| bite_matches_changed_path(bite, gate, path))
        })
        .collect();
    (full_run, Vec::new())
}

#[cfg(test)]
fn filter_changed_bites(
    config: &RatchetConfig,
    bites: Vec<BiteSpec>,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> Vec<BiteSpec> {
    partition_changed_bites(config, &[], bites, root, executor).0
}

#[allow(clippy::missing_errors_doc)]
pub fn run_bites(
    config: &RatchetConfig,
    root: &Path,
    gate_filter: Option<&str>,
    list_only: bool,
    executor: &dyn CommandExecutor,
) -> Result<BiteReport, String> {
    run_bites_with_options(
        config,
        root,
        &BiteOptions {
            gates: gate_filter.into_iter().map(str::to_owned).collect(),
            list_only,
            ..BiteOptions::default()
        },
        executor,
    )
}

struct BiteRunRecord {
    idx: usize,
    outcome: BiteOutcome,
    dur_ms: u64,
    cpu_secs: f64,
    exit_code: i32,
    silent_if_passed: bool,
}

fn run_plantable_bite_in_slot(
    bite: &BiteSpec,
    root: &Path,
    sandbox: &Path,
    root_stamp: &str,
) -> (BiteOutcome, u64, f64, i32) {
    let prep = prepare_bite_sandbox(root, sandbox, root_stamp)
        .and_then(|()| plant_bite_fault(sandbox, bite));
    match prep {
        Ok(()) => (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: true,
                detail: String::from("plantable"),
            },
            0,
            0.0,
            0,
        ),
        Err(err) => (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: err,
            },
            0,
            0.0,
            1,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_gate_bite_in_slot(
    bite: &BiteSpec,
    gate: &GateConfig,
    setup: &[String],
    root: &Path,
    sandbox: &Path,
    root_stamp: &str,
    cargo_target: &Path,
    executor: &dyn CommandExecutor,
) -> (BiteOutcome, u64, f64, i32) {
    let _ = fs::create_dir_all(cargo_target);
    let prep = prepare_bite_sandbox(root, sandbox, root_stamp)
        .and_then(|()| run_bite_setup(cargo_target, sandbox, setup, executor))
        .and_then(|()| plant_bite_fault(sandbox, bite));
    if let Err(err) = prep {
        return (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: err,
            },
            0,
            0.0,
            1,
        );
    }
    let bite_cmd = build_bite_shell_command(cargo_target, &gate.command, &bite.args);
    let (res, cpu_secs) = measure_child_cpu(|| executor.run_shell(&bite_cmd, sandbox));
    let combined = format!("{}\n{}", res.stdout, res.stderr);
    let (passed, detail) = evaluate_bite_output(bite, res.exit_code, &combined);
    (
        BiteOutcome {
            gate: bite.gate.clone(),
            name: bite.name.clone(),
            fault_kind: String::from(bite.fault.kind()),
            passed,
            detail,
        },
        res.duration_ms,
        cpu_secs,
        res.exit_code,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_single_bite(
    idx: usize,
    slot: usize,
    bite: &BiteSpec,
    gate: Option<&GateConfig>,
    setup: &[String],
    root: &Path,
    root_stamp: &str,
    check_plantable: bool,
    silent_if_passed: bool,
    executor: &dyn CommandExecutor,
) -> BiteRunRecord {
    if let Some(violation) = bite_expect_hygiene_violation(bite) {
        return BiteRunRecord {
            idx,
            outcome: BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: violation,
            },
            dur_ms: 0,
            cpu_secs: 0.0,
            exit_code: 1,
            silent_if_passed: false,
        };
    }
    let lease = acquire_bite_slot(root, slot);
    let sandbox = &lease.path;
    let (cargo_target, persistent_target) =
        resolve_bite_cargo_target(root, sandbox, slot, lease.ephemeral);
    let (outcome, dur_ms, cpu_secs, exit_code) = if check_plantable {
        run_plantable_bite_in_slot(bite, root, sandbox, root_stamp)
    } else if let Some(gate) = gate {
        run_gate_bite_in_slot(
            bite,
            gate,
            setup,
            root,
            sandbox,
            root_stamp,
            &cargo_target,
            executor,
        )
    } else {
        (
            BiteOutcome {
                gate: bite.gate.clone(),
                name: bite.name.clone(),
                fault_kind: String::from(bite.fault.kind()),
                passed: false,
                detail: format!("gate '{}' not found in ratchet.toml", bite.gate),
            },
            0,
            0.0,
            1,
        )
    };
    if !check_plantable && (persistent_target || cargo_target.is_dir()) {
        scrub_cargo_target_artifacts_in_sandbox(&cargo_target, Some(sandbox), &bite.fault);
    }
    drop(lease);
    BiteRunRecord {
        idx,
        outcome,
        dur_ms,
        cpu_secs,
        exit_code,
        silent_if_passed,
    }
}

type IndexedBites<'a> = Vec<(usize, &'a BiteSpec, bool, bool)>;

#[allow(clippy::missing_errors_doc, clippy::cast_precision_loss)]
pub fn run_bites_with_options(
    config: &RatchetConfig,
    root: &Path,
    opts: &BiteOptions,
    executor: &dyn CommandExecutor,
) -> Result<BiteReport, String> {
    prune_dead_origin_bite_slots();
    let bites_cfg = load_bites_config(root)?;
    let setup = bites_cfg.setup;
    let bites = bites_cfg.bites;
    let pr_gates: BTreeSet<&str> = config
        .gates
        .iter()
        .filter(|g| matches!(g.tier.as_str(), "0" | "1"))
        .map(|g| g.name.as_str())
        .collect();
    let scope_to_pr_tiers = (opts.pull_request_gates || opts.changed) && opts.gates.is_empty();
    let mut filtered: Vec<BiteSpec> = bites
        .into_iter()
        .filter(|b| opts.gates.is_empty() || opts.gates.iter().any(|g| g == &b.gate))
        .filter(|b| !scope_to_pr_tiers || pr_gates.contains(b.gate.as_str()))
        .collect();
    let mut unchanged_plantable = Vec::new();
    if opts.changed {
        let (full, plant_only) = partition_changed_bites(config, &setup, filtered, root, executor);
        filtered = full;
        unchanged_plantable = plant_only;
    }
    if let Some((index, total)) = opts.shard {
        let weights = opts
            .timing
            .as_deref()
            .map(load_bite_timing_weights)
            .unwrap_or_default();
        let assigned = partition_bite_indices(&filtered, total, &weights);
        filtered = filtered
            .into_iter()
            .enumerate()
            .filter_map(|(i, b)| (assigned[i] == index).then_some(b))
            .collect();
        unchanged_plantable.clear();
    }
    if let Some(limit) = opts.limit {
        filtered.truncate(limit);
        unchanged_plantable.truncate(limit.saturating_sub(filtered.len()));
    }
    if opts.list_only {
        let outcomes = filtered
            .into_iter()
            .map(|b| BiteOutcome {
                gate: b.gate,
                name: b.name,
                fault_kind: String::from(b.fault.kind()),
                passed: true,
                detail: String::from("listed"),
            })
            .collect();
        return Ok(BiteReport {
            passed: true,
            outcomes,
        });
    }
    let root_stamp = compute_root_slot_stamp(root);
    let gate_map: BTreeMap<&str, &GateConfig> =
        config.gates.iter().map(|g| (g.name.as_str(), g)).collect();
    let workers = if executor.supports_parallel() {
        opts.jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
            .max(1)
    } else {
        1
    };
    let mut scheduled: IndexedBites<'_> =
        Vec::with_capacity(filtered.len() + unchanged_plantable.len());
    for (idx, bite) in filtered.iter().enumerate() {
        scheduled.push((idx, bite, opts.check_plantable, false));
    }
    let base_idx = filtered.len();
    for (offset, bite) in unchanged_plantable.iter().enumerate() {
        scheduled.push((base_idx + offset, bite, true, true));
    }
    let (parallel_items, alone_items): (IndexedBites<'_>, IndexedBites<'_>) = scheduled
        .into_iter()
        .partition(|&(_, b, plant_only, _)| !b.alone || plant_only);
    let mut records = Vec::with_capacity(parallel_items.len() + alone_items.len());
    if workers > 1 && parallel_items.len() > 1 {
        let next_idx = AtomicUsize::new(0);
        let pool_size = workers.min(parallel_items.len());
        let (tx, rx) = mpsc::channel();
        let stamp_ref = root_stamp.as_str();
        std::thread::scope(|s| {
            for slot in 0..pool_size {
                let tx_w = tx.clone();
                let items_ref = &parallel_items;
                let gate_map_ref = &gate_map;
                let setup_ref = &setup;
                let next_ref = &next_idx;
                s.spawn(move || {
                    let sys = SystemExecutor;
                    loop {
                        let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(&(idx, bite, plant_mode, silent_pass)) = items_ref.get(pos) else {
                            break;
                        };
                        let gate = gate_map_ref.get(bite.gate.as_str()).copied();
                        let rec = execute_single_bite(
                            idx,
                            slot,
                            bite,
                            gate,
                            setup_ref,
                            root,
                            stamp_ref,
                            plant_mode,
                            silent_pass,
                            &sys,
                        );
                        let _ = tx_w.send(rec);
                    }
                });
            }
            drop(tx);
            for rec in rx {
                records.push(rec);
            }
        });
    } else {
        for &(idx, bite, plant_mode, silent_pass) in &parallel_items {
            let gate = gate_map.get(bite.gate.as_str()).copied();
            records.push(execute_single_bite(
                idx,
                0,
                bite,
                gate,
                &setup,
                root,
                &root_stamp,
                plant_mode,
                silent_pass,
                executor,
            ));
        }
    }
    for &(idx, bite, plant_mode, silent_pass) in &alone_items {
        let gate = gate_map.get(bite.gate.as_str()).copied();
        records.push(execute_single_bite(
            idx,
            0,
            bite,
            gate,
            &setup,
            root,
            &root_stamp,
            plant_mode,
            silent_pass,
            executor,
        ));
    }
    records.sort_by_key(|r| r.idx);
    let mut outcomes = Vec::with_capacity(records.len());
    let mut all_passed = true;
    for rec in records {
        if rec.silent_if_passed && rec.outcome.passed {
            continue;
        }
        if let Some(timing_path) = opts.timing.as_deref() {
            let mut fields = vec![
                (String::from("kind"), JsonValue::Str(String::from("fault"))),
                (
                    String::from("key"),
                    JsonValue::Str(format!("bite:{}/{}", rec.outcome.gate, rec.outcome.name)),
                ),
                (
                    String::from("gate"),
                    JsonValue::Str(rec.outcome.gate.clone()),
                ),
                (
                    String::from("bite"),
                    JsonValue::Str(rec.outcome.name.clone()),
                ),
                (
                    String::from("seconds"),
                    JsonValue::Float(format!("{:.3}", (rec.dur_ms as f64) / 1000.0)),
                ),
                (
                    String::from("cpu"),
                    JsonValue::Float(format!("{:.3}", rec.cpu_secs)),
                ),
                (
                    String::from("status"),
                    JsonValue::Str(String::from(if rec.outcome.passed {
                        "green"
                    } else {
                        "red"
                    })),
                ),
                (
                    String::from("exit"),
                    JsonValue::I64(i64::from(rec.exit_code)),
                ),
            ];
            fields.extend(crate::ci_ops::run_stamp(root, None));
            let _ = append_jsonl(timing_path, &JsonValue::Object(fields));
        }
        if !rec.outcome.passed {
            all_passed = false;
        }
        outcomes.push(rec.outcome);
    }
    Ok(BiteReport {
        passed: all_passed,
        outcomes,
    })
}

fn self_bite_git_init(dir: &Path) {
    let run = |args: &[&str]| {
        let _ = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "bite")
            .env("GIT_AUTHOR_EMAIL", "bite@example.invalid")
            .env("GIT_COMMITTER_NAME", "bite")
            .env("GIT_COMMITTER_EMAIL", "bite@example.invalid")
            .output();
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["add", "-A"]);
    run(&["commit", "-q", "--no-gpg-sign", "-m", "feat(core): clean"]);
}

#[must_use]
pub fn run_self_bites() -> BiteReport {
    let mut outcomes = Vec::new();

    let commits_bit = subject_faults("feat(core): add gate").is_empty()
        && !subject_faults("fixed stuff.").is_empty();
    outcomes.push(BiteOutcome {
        gate: String::from("commits"),
        name: String::from("bad commit subject"),
        fault_kind: String::from("self"),
        passed: commits_bit,
        detail: String::from(if commits_bit { "bites" } else { "did not bite" }),
    });

    let clean_wf = "name: ci\non: [push]\npermissions:\n  contents: read\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n";
    let bad_wf = clean_wf.replace("@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5", "@v5");
    let pins_bit = check_workflow(".github/workflows/ci.yml", clean_wf).is_empty()
        && !check_workflow(".github/workflows/ci.yml", &bad_wf).is_empty();
    outcomes.push(BiteOutcome {
        gate: String::from("pins"),
        name: String::from("unpinned action"),
        fault_kind: String::from("self"),
        passed: pins_bit,
        detail: String::from(if pins_bit { "bites" } else { "did not bite" }),
    });

    let sandbox = make_temp_sandbox("self");
    let _ = fs::create_dir_all(sandbox.join("src"));
    let _ = fs::write(sandbox.join("src/a.py"), "def f(a, b):\n    return a + b\n");
    let _ = fs::write(
        sandbox.join("GLOSSARY.md"),
        "# Glossary\n\n**Customer**: Who buys.\n_Avoid_: client\n",
    );
    let _ = fs::write(sandbox.join("README.md"), "# Demo\n\nThe customer pays.\n");
    let _ = fs::write(
        sandbox.join("flags.toml"),
        "[[flag]]\nkey = \"dark\"\nowner = \"core\"\ndefault = false\nremove-by = 2999-01-01\nreason = \"dark\"\n",
    );
    self_bite_git_init(&sandbox);

    let marker_opts = DiffGateOptions {
        base: Some(String::from("HEAD")),
        ..DiffGateOptions::default()
    };
    let clean_markers = run_markers(&sandbox, &marker_opts).passed;
    let _ = fs::write(
        sandbox.join("src/a.py"),
        "def f(a, b):\n    return a + b  # TODO later\n",
    );
    let faulty_markers = !run_markers(&sandbox, &marker_opts).passed;
    let markers_bit = clean_markers && faulty_markers;
    outcomes.push(BiteOutcome {
        gate: String::from("markers"),
        name: String::from("planted TODO marker"),
        fault_kind: String::from("self"),
        passed: markers_bit,
        detail: String::from(if markers_bit { "bites" } else { "did not bite" }),
    });

    let clean_prose = run_prose(&sandbox, Some("HEAD")).passed;
    let _ = fs::write(sandbox.join("README.md"), "# Demo\n\nThe client pays.\n");
    let faulty_prose = !run_prose(&sandbox, Some("HEAD")).passed;
    let prose_bit = clean_prose && faulty_prose;
    outcomes.push(BiteOutcome {
        gate: String::from("prose"),
        name: String::from("avoided glossary word"),
        fault_kind: String::from("self"),
        passed: prose_bit,
        detail: String::from(if prose_bit { "bites" } else { "did not bite" }),
    });

    let flag_opts = FlagsOptions {
        expired: true,
        ..FlagsOptions::default()
    };
    let clean_flags = run_flags(&sandbox, &flag_opts).passed;
    let _ = fs::write(
        sandbox.join("flags.toml"),
        "[[flag]]\nkey = \"dark\"\nowner = \"core\"\ndefault = false\nremove-by = 2000-01-01\nreason = \"overdue\"\n",
    );
    let faulty_flags = !run_flags(&sandbox, &flag_opts).passed;
    let flags_bit = clean_flags && faulty_flags;
    outcomes.push(BiteOutcome {
        gate: String::from("flags"),
        name: String::from("overdue feature flag"),
        fault_kind: String::from("self"),
        passed: flags_bit,
        detail: String::from(if flags_bit { "bites" } else { "did not bite" }),
    });

    let _ = fs::remove_dir_all(&sandbox);
    let passed = outcomes.iter().all(|o| o.passed);
    BiteReport { passed, outcomes }
}

fn format_bite_output_tail(combined: &str) -> String {
    const MAX_LINES: usize = 5;
    const MAX_CHARS: usize = 240;
    let non_empty: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if non_empty.is_empty() {
        return String::new();
    }
    let start = non_empty.len().saturating_sub(MAX_LINES);
    let joined = non_empty[start..].join(" | ");
    let mut clipped: String = joined.chars().take(MAX_CHARS).collect();
    if joined.chars().count() > MAX_CHARS {
        clipped.push_str("...");
    }
    format!(" (output tail: {clipped})")
}

fn evaluate_bite_output(bite: &BiteSpec, exit_code: i32, combined: &str) -> (bool, String) {
    if exit_code == 0 {
        return (
            false,
            String::from("gate passed on planted fault (did not bite)"),
        );
    }
    for forbidden in &bite.forbid {
        if combined.contains(forbidden.as_str()) {
            return (
                false,
                format!("output matched forbidden pattern '{forbidden}'"),
            );
        }
    }
    for expected in &bite.expect {
        if !combined.contains(expected.as_str()) {
            if !bite.allow_crash
                && (combined.contains("Traceback (most recent call last)")
                    || combined.contains("panicked at"))
            {
                return (
                    false,
                    String::from("gate crashed instead of emitting expected diagnostic"),
                );
            }
            let tail = format_bite_output_tail(combined);
            return (
                false,
                format!("output missing expected diagnostic '{expected}'{tail}"),
            );
        }
    }
    (true, format!("bit with exit code {exit_code}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReadyReport {
    pub ready: bool,
    pub merge_policy: String,
    pub touched_guards: Vec<String>,
    pub gate_count: usize,
    pub reasons: Vec<String>,
}

impl MergeReadyReport {
    #[must_use]
    pub fn verdict_line(&self) -> &'static str {
        if self.ready {
            return "merge: agent";
        }
        let has_unproven = self.reasons.iter().any(|r| r.starts_with("unproven:"));
        let all_wait = self
            .reasons
            .iter()
            .all(|r| r.starts_with("unproven:") || r.starts_with("current:"));
        if has_unproven && all_wait {
            "merge: wait"
        } else {
            "merge: owner"
        }
    }

    #[must_use]
    pub fn format_workflow_text(&self) -> String {
        let mut out = format!("{}\n", self.verdict_line());
        for reason in &self.reasons {
            let _ = writeln!(out, "{reason}");
        }
        out
    }

    #[must_use]
    pub fn format_markdown_report(&self, head: &str) -> String {
        let short: String = head.chars().take(12).collect();
        let verdict = self.verdict_line();
        if self.ready {
            return format!(
                "<!-- ratchet:merge -->\n**{verdict}** at `{short}`: the merge judge found nothing to wait for.\n"
            );
        }
        let lead = if verdict == "merge: wait" {
            "Nothing here is the owner's to decide: the merge judge holds this pull request until what each reason waits for has happened"
        } else {
            "The merge judge leaves this pull request to the owner"
        };
        let mut out = format!("<!-- ratchet:merge -->\n**{verdict}** at `{short}`. {lead}:\n\n");
        for reason in &self.reasons {
            if let Some((code, text)) = reason.split_once(": ") {
                let _ = writeln!(out, "- `{code}`: {text}");
            } else {
                let _ = writeln!(out, "- {reason}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("ready"), JsonValue::Bool(self.ready)),
            (
                String::from("merge_policy"),
                JsonValue::Str(self.merge_policy.clone()),
            ),
            (
                String::from("touched_guards"),
                JsonValue::Array(
                    self.touched_guards
                        .iter()
                        .cloned()
                        .map(JsonValue::Str)
                        .collect(),
                ),
            ),
            (
                String::from("gate_count"),
                JsonValue::U64(self.gate_count as u64),
            ),
            (
                String::from("reasons"),
                JsonValue::Array(self.reasons.iter().cloned().map(JsonValue::Str).collect()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let verdict = if self.ready {
            "agent-merge-ready"
        } else {
            "owner-review-required"
        };
        let mut out = format!(
            "merge-ready: {verdict} (policy={}, gates={})\n",
            self.merge_policy, self.gate_count
        );
        for reason in &self.reasons {
            let _ = writeln!(out, "  - {reason}");
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct MergeReadyOptions {
    pub attestation: Option<PathBuf>,
    pub attestation_pubkey: Option<String>,
    pub attestation_dir: Option<PathBuf>,
    pub require_attestation: bool,
    pub target: Option<String>,
    pub current: bool,
    pub tier1: Option<String>,
    pub tier2: Option<String>,
    pub deep: Option<String>,
    pub pr_tier2: Option<String>,
    pub fixes_tier2: bool,
    pub report_path: Option<PathBuf>,
}

#[must_use]
pub fn load_config_or_manifest(root: &Path) -> Option<RatchetConfig> {
    if let Ok(cfg) = RatchetConfig::load(&root.join(CONFIG_FILENAME)) {
        return Some(cfg);
    }
    let manifest_path = root.join("guards/manifest.toml");
    let text = fs::read_to_string(&manifest_path).ok()?;
    let parsed = parse_toml(&text).ok()?;
    let mut cfg = RatchetConfig::default();
    if let Some(groups) = parsed.get("group").and_then(TomlValue::as_array) {
        for tbl in groups.iter().filter_map(TomlValue::as_table) {
            let name = tbl
                .get("name")
                .and_then(TomlValue::as_str)
                .unwrap_or("guard")
                .to_owned();
            let paths = tbl
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            let mode = tbl
                .get("edit")
                .and_then(TomlValue::as_str)
                .unwrap_or("deny")
                .to_owned();
            cfg.guards.push(GuardConfig {
                name,
                reason: String::new(),
                paths,
                mode,
            });
        }
    }
    cfg.gates.push(GateConfig {
        name: String::from("manifest"),
        question: String::from("guards"),
        tier: String::from("0"),
        command: String::from("true"),
        timeout_seconds: None,
        shards: None,
        paths: Vec::new(),
        tool: String::new(),
    });
    Some(cfg)
}

fn check_deep_status(root: &Path, spec: &str, opts: &MergeReadyOptions, reasons: &mut Vec<String>) {
    let tier2_fixed = opts.fixes_tier2 && opts.pr_tier2.as_deref() == Some("green");
    match spec {
        "green" | "none" => return,
        "red" => {
            if !tier2_fixed {
                reasons.push(String::from("tier2: default branch tier 2 is red"));
            }
            return;
        }
        "wait" | "unproven" => {
            reasons.push(String::from(
                "unproven: default branch tip is not yet proven by tier 2",
            ));
            return;
        }
        _ => {}
    }
    let path = if Path::new(spec).is_absolute() {
        PathBuf::from(spec)
    } else {
        root.join(spec)
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        reasons.push(format!("tier2: deep answer '{spec}' cannot be read"));
        return;
    };
    let Ok(val) = parse_json(&raw) else {
        reasons.push(format!("tier2: deep answer '{spec}' is not valid JSON"));
        return;
    };
    if let Some(status) = val.get("status").and_then(JsonValue::as_str) {
        check_deep_status(root, status, opts, reasons);
        return;
    }
    let Some(runs) = val.get("runs").and_then(JsonValue::as_array) else {
        reasons.push(String::from(
            "tier2: deep answer could not read forge runs for the default branch",
        ));
        return;
    };
    let mut saw_green = false;
    for run in runs {
        match run.get("state").and_then(JsonValue::as_str) {
            Some("red") => {
                if !tier2_fixed {
                    reasons.push(String::from("tier2: default branch tier 2 is red"));
                }
                return;
            }
            Some("green") => saw_green = true,
            _ => {}
        }
    }
    if !saw_green {
        let start = val
            .get("start")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        let detail = if start.is_empty() {
            String::from("unproven: default branch tip is not yet proven by tier 2")
        } else {
            format!("unproven: {start}")
        };
        reasons.push(detail);
    }
}

#[must_use]
pub fn evaluate_merge_ready(
    config: &RatchetConfig,
    root: &Path,
    base: &str,
    head: &str,
    executor: &dyn CommandExecutor,
) -> MergeReadyReport {
    evaluate_merge_ready_with_options(
        config,
        root,
        base,
        head,
        &MergeReadyOptions::default(),
        executor,
    )
}

fn check_review_attestation(
    config: &RatchetConfig,
    root: &Path,
    head: &str,
    opts: &MergeReadyOptions,
    executor: &dyn CommandExecutor,
    reasons: &mut Vec<String>,
) {
    let active = opts.require_attestation
        || opts.attestation.is_some()
        || config.review_attestation.required;
    if !active {
        return;
    }
    let commit_out = executor.run_program("git", &["rev-parse", "--verify", "--quiet", head], root);
    let tree_ref = format!("{head}^{{tree}}");
    let tree_out = executor.run_program(
        "git",
        &["rev-parse", "--verify", "--quiet", &tree_ref],
        root,
    );
    let commit_sha = commit_out.stdout.trim();
    let tree_hash = tree_out.stdout.trim();
    if commit_out.exit_code != 0
        || tree_out.exit_code != 0
        || commit_sha.is_empty()
        || tree_hash.is_empty()
    {
        reasons.push(String::from(
            "review-attestation: could not resolve head commit or tree hash",
        ));
        return;
    }
    let att_dir = opts
        .attestation_dir
        .clone()
        .or_else(|| {
            config
                .review_attestation
                .attestation_dir
                .as_deref()
                .map(PathBuf::from)
        })
        .unwrap_or_else(default_attestation_dir);
    let repo_name = if config.project.name.trim().is_empty() {
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_owned()
    } else {
        config.project.name.clone()
    };
    let att_path = opts
        .attestation
        .clone()
        .unwrap_or_else(|| review_attestation_path(&att_dir, &repo_name, tree_hash));
    let Ok(raw) = fs::read_to_string(&att_path) else {
        reasons.push(format!(
            "review-attestation: missing attestation at {}",
            att_path.display()
        ));
        return;
    };
    let att = match ReviewAttestation::parse_json(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            reasons.push(format!("review-attestation: {err}"));
            return;
        }
    };
    let pubkey_spec = opts
        .attestation_pubkey
        .clone()
        .or_else(|| config.review_attestation.pubkey_path.clone())
        .or_else(|| {
            let candidate = att_dir.join(DEFAULT_REVIEW_PUB_FILE);
            candidate
                .is_file()
                .then(|| candidate.to_string_lossy().into_owned())
        });
    let Some(pk_spec) = pubkey_spec else {
        reasons.push(String::from(
            "review-attestation: no trusted reviewer public key configured",
        ));
        return;
    };
    let trusted_pubkey = match load_key_32(&pk_spec) {
        Ok(pk) => pk,
        Err(err) => {
            reasons.push(format!(
                "review-attestation: invalid trusted public key: {err}"
            ));
            return;
        }
    };
    let verification = verify_review_attestation(
        &att,
        &VerifyReviewOptions {
            expected_tree_hash: Some(tree_hash.to_owned()),
            expected_commit_sha: Some(commit_sha.to_owned()),
            trusted_pubkey: Some(trusted_pubkey),
            require_approve: true,
            expected_issuer: None,
            expected_subject: None,
        },
    );
    if !verification.valid {
        for err in verification.errors {
            reasons.push(format!("review-attestation: {err}"));
        }
    }
}

struct MrGuardGroup {
    name: String,
    paths: Vec<String>,
    exclude: Vec<String>,
    additive: bool,
}

impl MrGuardGroup {
    fn matches(&self, path: &str, fold_case: bool) -> bool {
        let candidate = if fold_case {
            path.to_ascii_lowercase()
        } else {
            path.to_owned()
        };
        let included = self.paths.iter().any(|p| {
            let pat = if fold_case {
                p.to_ascii_lowercase()
            } else {
                p.clone()
            };
            glob_matches(&pat, &candidate)
        });
        let excluded = self.exclude.iter().any(|p| {
            let pat = if fold_case {
                p.to_ascii_lowercase()
            } else {
                p.clone()
            };
            glob_matches(&pat, &candidate)
        });
        included && !excluded
    }
}

struct MrDoor {
    name: String,
    reason: String,
    paths: Vec<String>,
    on: String,
}

impl MrDoor {
    fn matches(&self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        self.paths
            .iter()
            .any(|p| glob_matches(p, path) || glob_matches(&p.to_ascii_lowercase(), &lower))
    }
}

struct MrManifest {
    groups: Vec<MrGuardGroup>,
    doors: Vec<MrDoor>,
}

fn mr_git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn mr_git_show(root: &Path, rev: &str, path: &str) -> Option<String> {
    mr_git(root, &["show", &format!("{rev}:{path}")])
}

fn mr_path_exists_at(root: &Path, rev: &str, path: &str) -> bool {
    Command::new("git")
        .args(["cat-file", "-e", &format!("{rev}:{path}")])
        .current_dir(root)
        .status()
        .is_ok_and(|s| s.success())
}

static MR_IDX_SEQ: AtomicUsize = AtomicUsize::new(0);

fn mr_reviewed_tree(root: &Path, head: &str, record_rel: &str) -> Option<String> {
    let seq = MR_IDX_SEQ.fetch_add(1, Ordering::Relaxed);
    let idx_path =
        std::env::temp_dir().join(format!("ratchet-mr-idx-{}-{seq}", std::process::id()));
    let run_step = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .args(args)
            .env("GIT_INDEX_FILE", &idx_path)
            .current_dir(root)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let read_ok = run_step(&["read-tree", head]).is_some();
    let rm_ok =
        read_ok && run_step(&["update-index", "--force-remove", "--", record_rel]).is_some();
    let tree = if rm_ok {
        run_step(&["write-tree"])
    } else {
        None
    };
    let _ = fs::remove_file(&idx_path);
    tree.filter(|t| !t.is_empty())
}

fn load_mr_manifest(root: &Path, base_sha: &str, config: &RatchetConfig) -> MrManifest {
    if let Some(raw) = mr_git_show(root, base_sha, "guards/manifest.toml")
        && let Ok(parsed) = parse_toml(&raw)
    {
        let groups = parsed
            .get("group")
            .and_then(TomlValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(TomlValue::as_table)
                    .map(|tbl| {
                        let edit = tbl
                            .get("edit")
                            .and_then(TomlValue::as_str)
                            .unwrap_or("deny");
                        MrGuardGroup {
                            name: tbl
                                .get("name")
                                .and_then(TomlValue::as_str)
                                .unwrap_or("guard")
                                .to_owned(),
                            paths: tbl
                                .get("paths")
                                .and_then(TomlValue::as_string_list)
                                .unwrap_or_default(),
                            exclude: tbl
                                .get("exclude")
                                .and_then(TomlValue::as_string_list)
                                .unwrap_or_default(),
                            additive: edit == "append",
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let doors = parsed
            .get("door")
            .and_then(TomlValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(TomlValue::as_table)
                    .map(|tbl| MrDoor {
                        name: tbl
                            .get("name")
                            .and_then(TomlValue::as_str)
                            .unwrap_or("door")
                            .to_owned(),
                        reason: tbl
                            .get("reason")
                            .and_then(TomlValue::as_str)
                            .unwrap_or("one-way door")
                            .to_owned(),
                        paths: tbl
                            .get("paths")
                            .and_then(TomlValue::as_string_list)
                            .unwrap_or_default(),
                        on: tbl
                            .get("on")
                            .or_else(|| tbl.get("kind"))
                            .and_then(TomlValue::as_str)
                            .unwrap_or("change")
                            .to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        return MrManifest { groups, doors };
    }
    let groups = config
        .guards
        .iter()
        .map(|g| MrGuardGroup {
            name: g.name.clone(),
            paths: g.paths.clone(),
            exclude: Vec::new(),
            additive: matches!(g.mode.as_str(), "additive" | "append"),
        })
        .collect();
    MrManifest {
        groups,
        doors: Vec::new(),
    }
}

fn mr_diff_removes_lines(root: &Path, fork_sha: &str, head_sha: &str, path: &str) -> bool {
    let diff = mr_git(
        root,
        &[
            "--literal-pathspecs",
            "diff",
            "-U0",
            "--no-renames",
            fork_sha,
            head_sha,
            "--",
            path,
        ],
    )
    .unwrap_or_default();
    diff.lines()
        .any(|l| l.starts_with('-') && !l.starts_with("---"))
}

fn mr_is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn mr_verdict_slug(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("docs/features/")?;
    let slug = rest.strip_suffix("/verdict.json")?;
    mr_is_valid_slug(slug).then_some(slug)
}

fn mr_is_dispute_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix("docs/disputes/") else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".md") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() > 5
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn mr_is_adr_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix("docs/adr/") else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".md") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() > 5
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && mr_is_valid_slug(&stem[5..])
}

fn mr_is_pure_record_path(path: &str) -> bool {
    path == "GLOSSARY.md"
        || path == "docs/design-brief.md"
        || mr_is_adr_path(path)
        || (path.starts_with(".scratch/")
            && Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md")))
        || (path.starts_with("docs/features/") && path.ends_with("/spec.md"))
}

fn mr_extract_backticks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let item = after[..end].trim();
        if !item.is_empty() {
            out.push(item.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

fn mr_binding_stakes_and_events(binding: &str) -> (bool, Option<BTreeSet<String>>) {
    let mut high_consequence = false;
    let mut events: Option<BTreeSet<String>> = None;
    for line in binding.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- Stakes:")
            && rest.trim().trim_matches('`').trim() == "high-consequence"
        {
            high_consequence = true;
        }
        if let Some(rest) = trimmed.strip_prefix("- Life events:") {
            let mut set = BTreeSet::new();
            for part in rest.split(',') {
                let tok = part.trim().trim_matches('`').trim();
                if !tok.is_empty() && tok != "none" {
                    set.insert(tok.to_owned());
                }
            }
            events = Some(set);
        }
    }
    (high_consequence, events)
}

fn mr_test_path_globs(binding: &str) -> Vec<String> {
    let Some(section) = extract_markdown_section(binding, "## Test paths") else {
        return Vec::new();
    };
    for line in section.lines() {
        if let Some(rest) = line.trim().strip_prefix("- Tests:") {
            let plain = rest.trim().trim_matches('`').trim();
            if plain.to_ascii_lowercase().starts_with("none:") {
                return Vec::new();
            }
            return mr_extract_backticks(rest);
        }
    }
    Vec::new()
}

fn mr_guard_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    changed_files: &[String],
    manifest: &MrManifest,
    touched_guards: &mut BTreeSet<String>,
    reasons: &mut Vec<String>,
) {
    for path in changed_files {
        let direct = manifest.groups.iter().find(|g| g.matches(path, false));
        let group_info = if let Some(g) = direct {
            Some((g.name.as_str(), g.additive))
        } else if path == "guards/manifest.toml" {
            Some(("harness", false))
        } else {
            None
        };
        if let Some((name, additive)) = group_info {
            if additive {
                let kept = mr_path_exists_at(root, head_sha, path);
                let held = mr_path_exists_at(root, fork_sha, path);
                if !kept || (held && mr_diff_removes_lines(root, fork_sha, head_sha, path)) {
                    touched_guards.insert(format!("{name}:{path}"));
                    reasons.push(format!(
                        "guard: {path} ({name}): removes or modifies existing lines in an append-only guard path"
                    ));
                }
            } else {
                touched_guards.insert(format!("{name}:{path}"));
                reasons.push(format!("guard: {path} ({name})"));
            }
        } else if let Some(folded) = manifest.groups.iter().find(|g| g.matches(path, true)) {
            touched_guards.insert(format!("{}:{path}", folded.name));
            reasons.push(format!(
                "guard: {path} ({}): matches a guard pattern but for its case",
                folded.name
            ));
        }
    }
}

fn mr_stakes_reasons(
    changed_files: &[String],
    binding_before: Option<&str>,
    binding_tip: Option<&str>,
    thresh_before: Option<&str>,
    thresh_tip: Option<&str>,
    reasons: &mut Vec<String>,
) {
    let high = [binding_before, binding_tip]
        .into_iter()
        .flatten()
        .any(|b| mr_binding_stakes_and_events(b).0);
    if !high {
        return;
    }
    let mut globs = Vec::new();
    for text in [binding_before, binding_tip].into_iter().flatten() {
        if let Some(section) = extract_markdown_section(text, "## Absolute paths") {
            globs.extend(mr_extract_backticks(&section));
        }
    }
    for text in [thresh_before, thresh_tip].into_iter().flatten() {
        if let Ok(parsed) = parse_toml(text) {
            for (lang, val) in &parsed {
                if lang == "ceilings" {
                    continue;
                }
                if let Some(cov) = val
                    .as_table()
                    .and_then(|t| t.get("coverage"))
                    .and_then(TomlValue::as_table)
                {
                    for group in cov.values().filter_map(TomlValue::as_table) {
                        if group.get("absolute").and_then(TomlValue::as_bool) == Some(true)
                            && let Some(paths) =
                                group.get("paths").and_then(TomlValue::as_string_list)
                        {
                            globs.extend(paths);
                        }
                    }
                }
            }
        }
    }
    let hits: Vec<&str> = changed_files
        .iter()
        .filter(|path| globs.iter().any(|g| glob_matches(g, path)))
        .map(String::as_str)
        .collect();
    if !hits.is_empty() {
        reasons.push(format!(
            "stakes: {}: touches an absolute path in a high-consequence repository, which is the owner's merge (ADR 0101)",
            hits.join(", ")
        ));
    }
}

fn mr_door_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    changed_files: &[String],
    manifest: &MrManifest,
    doors_active: bool,
    reasons: &mut Vec<String>,
) {
    if !doors_active {
        return;
    }
    for path in changed_files {
        for door in manifest.doors.iter().filter(|d| d.matches(path)) {
            match door.on.as_str() {
                "rewrite" => {
                    if mr_path_exists_at(root, fork_sha, path) {
                        reasons.push(format!(
                            "door: {path} ({}): rewrites or deletes a file the default branch holds. {}",
                            door.name, door.reason
                        ));
                    }
                }
                "removal" => {
                    if mr_path_exists_at(root, fork_sha, path)
                        && (!mr_path_exists_at(root, head_sha, path)
                            || mr_diff_removes_lines(root, fork_sha, head_sha, path))
                    {
                        reasons.push(format!(
                            "door: {path} ({}): removes or alters content the default branch holds. {}",
                            door.name, door.reason
                        ));
                    }
                }
                _ => {
                    reasons.push(format!("door: {path} ({}): {}", door.name, door.reason));
                }
            }
        }
    }
}

fn mr_size_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    binding_before: Option<&str>,
    binding_tip: Option<&str>,
    thresh_before: Option<&str>,
    reasons: &mut Vec<String>,
) {
    let deployed = [binding_before, binding_tip]
        .into_iter()
        .flatten()
        .any(|b| {
            mr_binding_stakes_and_events(b)
                .1
                .is_some_and(|e| e.contains("deployed"))
        });
    if !deployed {
        return;
    }
    let Some(parsed) = thresh_before.and_then(|t| parse_toml(t).ok()) else {
        return;
    };
    let Some(change_tbl) = parsed
        .get("ceilings")
        .and_then(TomlValue::as_table)
        .and_then(|c| c.get("change"))
        .and_then(TomlValue::as_table)
    else {
        return;
    };
    let max_files = change_tbl
        .get("product_files")
        .and_then(TomlValue::as_i64)
        .and_then(|n| usize::try_from(n).ok());
    let max_lines = change_tbl
        .get("product_lines")
        .and_then(TomlValue::as_i64)
        .and_then(|n| usize::try_from(n).ok());
    if max_files.is_none() && max_lines.is_none() {
        return;
    }
    let test_globs = binding_before.map(mr_test_path_globs).unwrap_or_default();
    let numstat = mr_git(
        root,
        &["diff", "--numstat", "--no-renames", fork_sha, head_sha],
    )
    .unwrap_or_default();
    let mut product_files = 0usize;
    let mut product_added = 0usize;
    let mut product_deleted = 0usize;
    for (a, d, path) in numstat.lines().filter_map(|line| {
        let mut parts = line.splitn(3, '\t');
        Some((parts.next()?, parts.next()?, parts.next()?))
    }) {
        if mr_verdict_slug(path).is_some()
            || mr_is_pure_record_path(path)
            || mr_is_dispute_path(path)
            || test_globs.iter().any(|g| glob_matches(g, path))
        {
            continue;
        }
        product_files += 1;
        product_added += a.parse::<usize>().unwrap_or(0);
        product_deleted += d.parse::<usize>().unwrap_or(0);
    }
    if product_files > 0 && product_added <= product_deleted {
        return;
    }
    if let Some(limit) = max_files
        && product_files > limit
    {
        reasons.push(format!(
            "size: product files: {product_files} changed, over autonomous ceiling {limit}; the owner merges changes past the autonomous ceiling (ADR 0124)"
        ));
    }
    if let Some(limit) = max_lines
        && product_added > limit
    {
        reasons.push(format!(
            "size: product lines: {product_added} added, over autonomous ceiling {limit}; the owner merges changes past the autonomous ceiling (ADR 0124)"
        ));
    }
}

fn mr_dispute_reasons(
    root: &Path,
    head_sha: &str,
    changed_files: &[String],
    reasons: &mut Vec<String>,
) {
    let changed_set: BTreeSet<&str> = changed_files.iter().map(String::as_str).collect();
    for path in changed_files {
        if mr_is_dispute_path(path) {
            reasons.push(format!(
                "dispute: {path}: the change adds or edits a dispute, and the owner decides one"
            ));
        }
    }
    let listed = mr_git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            head_sha,
            "--",
            "docs/disputes",
        ],
    )
    .unwrap_or_default();
    for path in listed.lines().map(str::trim).filter(|p| !p.is_empty()) {
        if !mr_is_dispute_path(path) || changed_set.contains(path) {
            continue;
        }
        let text = mr_git_show(root, head_sha, path).unwrap_or_default();
        let status = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("- Status:").map(str::trim))
            .unwrap_or("open");
        if matches!(status, "upheld" | "rejected") {
            continue;
        }
        let named: Vec<&str> = changed_files
            .iter()
            .filter(|touched| text.contains(touched.as_str()))
            .map(String::as_str)
            .collect();
        if !named.is_empty() {
            reasons.push(format!(
                "dispute: {path} is open and names {}",
                named.join(", ")
            ));
        }
    }
}

fn mr_json_string_list(val: Option<&JsonValue>) -> Option<Vec<&str>> {
    let arr = val?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?);
    }
    Some(out)
}

fn mr_verdict_reasons(
    root: &Path,
    head_sha: &str,
    changed_files: &[String],
    require_verdict: bool,
    reasons: &mut Vec<String>,
) {
    let found: Vec<(&str, &str)> = changed_files
        .iter()
        .filter_map(|p| mr_verdict_slug(p).map(|slug| (p.as_str(), slug)))
        .collect();
    if found.is_empty() {
        if !require_verdict {
            return;
        }
        let all_records =
            !changed_files.is_empty() && changed_files.iter().all(|p| mr_is_pure_record_path(p));
        if all_records {
            for path in changed_files.iter().filter(|p| mr_is_adr_path(p)) {
                reasons.push(format!(
                    "record: {path} records a decision. Yours to agree."
                ));
            }
        } else {
            reasons.push(String::from(
                "record: no verdict record (docs/features/<slug>/verdict.json) is part of the change, so it is not the product of the pipeline",
            ));
        }
        return;
    }
    if found.len() > 1 {
        let names: Vec<&str> = found.iter().map(|(p, _)| *p).collect();
        reasons.push(format!(
            "record: the change touches {} verdict records ({}), and one change carries one",
            found.len(),
            names.join(", ")
        ));
        return;
    }
    let (vpath, expected_slug) = found[0];
    let parsed = mr_git_show(root, head_sha, vpath)
        .and_then(|raw| parse_json(&raw).ok())
        .filter(|v| v.as_object().is_some());
    let Some(data) = parsed else {
        reasons.push(format!("record: {vpath} is gone or is not a JSON object"));
        return;
    };
    if data.get("slug").and_then(JsonValue::as_str) != Some(expected_slug) {
        reasons.push(format!(
            "record: {vpath}: it names the feature {:?} and sits under '{expected_slug}'",
            data.get("slug").and_then(JsonValue::as_str)
        ));
    }
    let actual_tree = mr_reviewed_tree(root, head_sha, vpath);
    if actual_tree.is_none()
        || data.get("tree").and_then(JsonValue::as_str) != actual_tree.as_deref()
    {
        reasons.push(format!(
            "record: {vpath}: tree hash does not match the head's tree without the record: a commit came after the review, or the record is another change's"
        ));
    }
    if data.get("verdict").and_then(JsonValue::as_str) != Some("approve") {
        reasons.push(format!(
            "record: {vpath}: its verdict is {:?}, not 'approve'",
            data.get("verdict").and_then(JsonValue::as_str)
        ));
    }
    for (key, what) in [
        ("unresolved", "unresolved blocker or major finding"),
        ("openQuestions", "open question"),
    ] {
        match mr_json_string_list(data.get(key)) {
            None => reasons.push(format!(
                "record: {vpath}: its `{key}` is not a list of texts"
            )),
            Some(items) if !items.is_empty() => reasons.push(format!(
                "record: {vpath}: {} {what}(s): {}",
                items.len(),
                items.join("; ")
            )),
            Some(_) => {}
        }
    }
    let planned_guards = mr_json_string_list(data.get("guardEdits")).unwrap_or_default();
    if data.get("mergeRoute").and_then(JsonValue::as_str) == Some("owner")
        || !planned_guards.is_empty()
    {
        reasons.push(format!(
            "record: {vpath}: routed to merge: owner for planned guard edits"
        ));
    }
}

fn mr_is_assertion_line(line: &str) -> bool {
    let s = line.trim();
    if s.is_empty()
        || s.starts_with('#')
        || s.starts_with("//")
        || s.starts_with("/*")
        || s.starts_with('*')
        || s.starts_with("import ")
        || s.starts_with("from ")
        || s.starts_with("use ")
    {
        return false;
    }
    s.contains("assert")
        || s.contains("expect(")
        || s.contains("toBe")
        || s.contains("toEqual")
        || s.contains("toThrow")
        || s.contains("==")
        || s.contains("!=")
}

fn mr_test_tamper_reasons(
    root: &Path,
    fork_sha: &str,
    head_sha: &str,
    changed_files: &[String],
    binding_before: Option<&str>,
    reasons: &mut Vec<String>,
) {
    let globs = binding_before.map(mr_test_path_globs).unwrap_or_default();
    if globs.is_empty() {
        return;
    }
    let mut tampered = Vec::new();
    for path in changed_files {
        if !globs.iter().any(|g| glob_matches(g, path)) || !mr_path_exists_at(root, fork_sha, path)
        {
            continue;
        }
        if !mr_path_exists_at(root, head_sha, path) {
            tampered.push(path.as_str());
            continue;
        }
        let diff = mr_git(
            root,
            &[
                "--literal-pathspecs",
                "diff",
                "-U0",
                "--no-renames",
                fork_sha,
                head_sha,
                "--",
                path,
            ],
        )
        .unwrap_or_default();
        if diff
            .lines()
            .any(|l| l.starts_with('-') && !l.starts_with("---") && mr_is_assertion_line(&l[1..]))
        {
            tampered.push(path.as_str());
        }
    }
    if !tampered.is_empty() {
        reasons.push(format!(
            "test-contract-change: {}: modifies or deletes pre-existing test assertion(s) or test file(s); the owner merges test-contract changes (ADR 0125)",
            tampered.join(", ")
        ));
    }
}

fn evaluate_merge_ready_real_git(
    config: &RatchetConfig,
    root: &Path,
    base: &str,
    head: &str,
    touched_guards: &mut BTreeSet<String>,
    reasons: &mut Vec<String>,
) {
    let Some(base_sha) = mr_git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{commit}}"),
        ],
    )
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty()) else {
        reasons.push(format!(
            "refs: `{base}` names no commit here, so there is nothing to judge"
        ));
        return;
    };
    let Some(head_sha) = mr_git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{head}^{{commit}}"),
        ],
    )
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty()) else {
        reasons.push(format!(
            "refs: `{head}` names no commit here, so there is nothing to judge"
        ));
        return;
    };
    let Some(fork_sha) = mr_git(root, &["merge-base", &base_sha, &head_sha])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        reasons.push(format!(
            "refs: `{base}` and `{head}` share no history the judge can read"
        ));
        return;
    };
    let listed = mr_git(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &fork_sha,
            &head_sha,
        ],
    )
    .unwrap_or_default();
    let mut changed_files: Vec<String> = listed
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    changed_files.sort();

    let manifest = load_mr_manifest(root, &base_sha, config);
    let binding_before = mr_git_show(root, &fork_sha, BINDING_REL);
    let binding_tip = mr_git_show(root, &base_sha, BINDING_REL);
    let thresh_before = mr_git_show(root, &fork_sha, "quality/thresholds.toml");
    let thresh_tip = mr_git_show(root, &base_sha, "quality/thresholds.toml");

    let high_consequence = [binding_before.as_deref(), binding_tip.as_deref()]
        .into_iter()
        .flatten()
        .any(|b| mr_binding_stakes_and_events(b).0);
    let doors_active = high_consequence
        || [binding_before.as_deref(), binding_tip.as_deref()]
            .into_iter()
            .flatten()
            .any(|b| {
                mr_binding_stakes_and_events(b)
                    .1
                    .is_none_or(|e| e.contains("deployed") || e.contains("irreplaceable-data"))
            });
    let require_verdict =
        binding_tip.is_some() || mr_path_exists_at(root, &base_sha, CONFIG_FILENAME);

    mr_guard_reasons(
        root,
        &fork_sha,
        &head_sha,
        &changed_files,
        &manifest,
        touched_guards,
        reasons,
    );
    mr_stakes_reasons(
        &changed_files,
        binding_before.as_deref(),
        binding_tip.as_deref(),
        thresh_before.as_deref(),
        thresh_tip.as_deref(),
        reasons,
    );
    mr_size_reasons(
        root,
        &fork_sha,
        &head_sha,
        binding_before.as_deref(),
        binding_tip.as_deref(),
        thresh_before.as_deref(),
        reasons,
    );
    mr_door_reasons(
        root,
        &fork_sha,
        &head_sha,
        &changed_files,
        &manifest,
        doors_active,
        reasons,
    );
    mr_dispute_reasons(root, &head_sha, &changed_files, reasons);
    mr_verdict_reasons(root, &head_sha, &changed_files, require_verdict, reasons);
    mr_test_tamper_reasons(
        root,
        &fork_sha,
        &head_sha,
        &changed_files,
        binding_before.as_deref(),
        reasons,
    );
}

fn normalize_branch_ref(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| trimmed.strip_prefix("refs/heads/"))
        .or_else(|| trimmed.strip_prefix("origin/"))
        .unwrap_or(trimmed)
}

fn is_default_base_ref(root: &Path, candidate: &str) -> bool {
    let branch = normalize_branch_ref(candidate);
    if matches!(branch, "main" | "master" | "trunk") {
        return true;
    }
    if git_dirs(root).is_some()
        && let Some(sym) = mr_git(
            root,
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
    {
        let origin_default = normalize_branch_ref(&sym);
        if !origin_default.is_empty() && branch == origin_default {
            return true;
        }
    }
    false
}

fn default_branch_ref(root: &Path) -> Option<String> {
    git_dirs(root)?;
    let mut candidates: Vec<String> = mr_git(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .map(|sym| sym.trim().to_owned())
    .filter(|s| !s.is_empty())
    .into_iter()
    .collect();
    for name in [
        "origin/main",
        "main",
        "origin/master",
        "master",
        "origin/trunk",
        "trunk",
    ] {
        candidates.push(String::from(name));
    }
    for cand in candidates {
        let rev = format!("{cand}^{{commit}}");
        if mr_git(root, &["rev-parse", "--verify", "--quiet", &rev]).is_some() {
            return Some(cand);
        }
    }
    None
}

fn is_hex_base_on_default_branch(root: &Path, sha: &str) -> bool {
    let Some(default_ref) = default_branch_ref(root) else {
        return false;
    };
    mr_git(root, &["merge-base", "--is-ancestor", sha, &default_ref]).is_some()
}

#[derive(Clone, Copy)]
struct GitHubBaseEnv<'a> {
    event: Option<&'a str>,
    base_ref: Option<&'a str>,
    workspace: Option<&'a str>,
}

fn github_env_applies_to_root(root: &Path, gh_workspace: Option<&str>) -> bool {
    let Some(ws) = gh_workspace.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let ws_canon = fs::canonicalize(ws).unwrap_or_else(|_| PathBuf::from(ws));
    root_canon.starts_with(&ws_canon)
}

fn check_non_default_base_reasons(
    root: &Path,
    base: &str,
    target: Option<&str>,
    gh: GitHubBaseEnv<'_>,
    reasons: &mut Vec<String>,
) {
    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty())
        && !is_default_base_ref(root, t)
    {
        reasons.push(format!(
            "non-default-base: pull request targets stacked branch '{t}'; retarget to default branch before merging"
        ));
    }
    let trimmed_base = base.trim();
    if !trimmed_base.is_empty() {
        let base_is_default = if crate::ci_ops::is_hex_commit(trimmed_base) {
            is_hex_base_on_default_branch(root, trimmed_base)
        } else {
            is_default_base_ref(root, trimmed_base)
        };
        if !base_is_default {
            reasons.push(format!(
                "non-default-base: merge-ready evaluated against stacked base '{trimmed_base}'; verify against default branch before merging"
            ));
        }
    }
    if github_env_applies_to_root(root, gh.workspace)
        && matches!(gh.event, Some("pull_request" | "pull_request_target"))
        && let Some(gh_b) = gh.base_ref.map(str::trim).filter(|s| !s.is_empty())
        && !is_default_base_ref(root, gh_b)
    {
        reasons.push(format!(
            "non-default-base: GITHUB_BASE_REF targets stacked branch '{gh_b}'; retarget to default branch before merging"
        ));
    }
}

#[must_use]
pub fn evaluate_merge_ready_with_options(
    config: &RatchetConfig,
    root: &Path,
    base: &str,
    head: &str,
    opts: &MergeReadyOptions,
    executor: &dyn CommandExecutor,
) -> MergeReadyReport {
    let mut touched_guards = BTreeSet::new();
    let mut reasons = Vec::new();
    if config.project.merge == "owner" {
        reasons.push(String::from("project.merge policy is set to 'owner'"));
    }
    if config.gates.is_empty() {
        reasons.push(String::from("no gates defined in ratchet.toml"));
    }
    let gh_event = std::env::var("GITHUB_EVENT_NAME").ok();
    let gh_base_ref = std::env::var("GITHUB_BASE_REF").ok();
    let gh_workspace = std::env::var("GITHUB_WORKSPACE").ok();
    check_non_default_base_reasons(
        root,
        base,
        opts.target.as_deref(),
        GitHubBaseEnv {
            event: gh_event.as_deref(),
            base_ref: gh_base_ref.as_deref(),
            workspace: gh_workspace.as_deref(),
        },
        &mut reasons,
    );
    if git_dirs(root).is_some() {
        evaluate_merge_ready_real_git(config, root, base, head, &mut touched_guards, &mut reasons);
    } else {
        let range = format!("{base}...{head}");
        let diff = executor.run_program("git", &["diff", "--name-only", &range], root);
        let mut changed_files: Vec<String> = if diff.exit_code == 0 {
            diff.stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            let fallback = executor.run_program("git", &["diff", "--name-only", base, head], root);
            fallback
                .stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        };
        changed_files.sort();
        for file in &changed_files {
            for guard in &config.guards {
                if guard.paths.iter().any(|p| glob_matches(p, file)) {
                    touched_guards.insert(format!("{}:{file}", guard.name));
                }
            }
        }
        if !touched_guards.is_empty() {
            reasons.push(format!(
                "diff touches {} guarded path(s)",
                touched_guards.len()
            ));
        }
    }
    if let Some(target) = opts.target.as_deref() {
        let expected_base = base.strip_prefix("origin/").unwrap_or(base);
        if target != expected_base {
            reasons.push(format!(
                "target: pull request targets '{target}', not '{expected_base}'"
            ));
        }
    }
    if opts.current {
        let anc = executor.run_program("git", &["merge-base", "--is-ancestor", base, head], root);
        if anc.exit_code != 0 {
            reasons.push(format!("current: branch is behind '{base}'"));
        }
    }
    if opts.tier1.as_deref() == Some("red") {
        reasons.push(String::from("tier1: default branch tier 1 is red"));
    }
    if opts.tier2.as_deref() == Some("red")
        && !(opts.fixes_tier2 && opts.pr_tier2.as_deref() == Some("green"))
    {
        reasons.push(String::from("tier2: default branch tier 2 is red"));
    }
    if let Some(deep) = opts.deep.as_deref() {
        check_deep_status(root, deep, opts, &mut reasons);
    }
    check_review_attestation(config, root, head, opts, executor, &mut reasons);

    let ready = reasons.is_empty();
    MergeReadyReport {
        ready,
        merge_policy: config.project.merge.clone(),
        touched_guards: touched_guards.into_iter().collect(),
        gate_count: config.gates.len(),
        reasons,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchCiReport {
    pub ok: bool,
    pub message: String,
}

#[must_use]
pub fn run_watch_ci(
    branch: Option<&str>,
    repo: Option<&str>,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> WatchCiReport {
    let mut args = vec!["run", "list", "--limit", "5"];
    if let Some(b) = branch {
        args.push("--branch");
        args.push(b);
    }
    if let Some(r) = repo {
        args.push("--repo");
        args.push(r);
    }
    let list = executor.run_program("gh", &args, root);
    if list.exit_code != 0 {
        return WatchCiReport {
            ok: false,
            message: format!("gh run list failed: {}", list.stderr.trim()),
        };
    }
    let trimmed = list.stdout.trim();
    if trimmed.is_empty() {
        return WatchCiReport {
            ok: true,
            message: String::from("watch-ci: no workflow runs found"),
        };
    }
    WatchCiReport {
        ok: true,
        message: format!("watch-ci:\n{trimmed}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextRecommendation {
    pub action: String,
    pub reason: String,
}

impl NextRecommendation {
    #[must_use]
    pub fn format_text(&self) -> String {
        format!("next: {}\nwhy: {}\n", self.action, self.reason)
    }
}

#[must_use]
pub fn recommend_next(root: &Path) -> NextRecommendation {
    let config_path = root.join(CONFIG_FILENAME);
    let legacy_binding = root.join("docs/process/binding.md");
    if !config_path.is_file() {
        if legacy_binding.is_file() {
            return NextRecommendation {
                action: String::from("ratchet migrate --apply"),
                reason: String::from("legacy docs/process/binding.md found without ratchet.toml"),
            };
        }
        return NextRecommendation {
            action: String::from("adopt ratchet and create ratchet.toml"),
            reason: String::from("no ratchet.toml or legacy binding found"),
        };
    }
    let open_disputes = list_disputes(root)
        .into_iter()
        .filter(|d| d.status == "open")
        .count();
    if open_disputes > 0 {
        return NextRecommendation {
            action: String::from("ratchet dispute --list"),
            reason: format!("{open_disputes} open dispute(s) in docs/disputes/"),
        };
    }
    let owed_count = count_owed_items(root);
    if owed_count > 0 {
        return NextRecommendation {
            action: String::from("resolve owed items in quality/owed.toml"),
            reason: format!("{owed_count} owed item(s) recorded"),
        };
    }
    let features_dir = root.join("docs/features");
    if let Ok(entries) = fs::read_dir(&features_dir)
        && let Some(active) = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .next()
    {
        return NextRecommendation {
            action: format!("continue feature '{active}' and run ratchet check"),
            reason: format!("active feature directory docs/features/{active}"),
        };
    }
    if let Some(dirs) = git_dirs(root)
        && let Some(head) = read_head(&dirs.git_dir)
        && let Some(branch) = head.branch()
        && matches!(branch, "main" | "master")
    {
        return NextRecommendation {
            action: String::from("create a feature branch off main"),
            reason: format!("currently on default branch '{branch}'"),
        };
    }
    NextRecommendation {
        action: String::from("ratchet check"),
        reason: String::from("workspace is ready for gate verification"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditFinding {
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub ok: bool,
    pub findings: Vec<AuditFinding>,
}

impl AuditReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let items = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("severity"), JsonValue::Str(f.severity.clone())),
                    (String::from("message"), JsonValue::Str(f.message.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("findings"), JsonValue::Array(items)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(out, "[{}] {}", f.severity, f.message);
        }
        let verdict = if self.ok { "ok" } else { "failed" };
        let _ = writeln!(
            out,
            "ratchet audit: {verdict} ({} findings)",
            self.findings.len()
        );
        out
    }
}

const BUILTIN_PLUGIN_GATE_NAMES: [&str; 21] = [
    "flags",
    "markers",
    "markers-staged",
    "prose",
    "snapshots-check",
    "ratchet-lowered",
    "suppressions",
    "suppressions-staged",
    "comments",
    "commits",
    "bite",
    "change-size",
    "guard-diff",
    "settings-check",
    "conformance",
    "incidents",
    "triggers",
    "pins",
    "secrets",
    "secrets-staged",
    "hooks-installed",
];

const BUILTIN_PLUGIN_CMD_PREFIXES: [&str; 4] = [
    "ratchet gate ",
    "ratchet conformance",
    "ratchet triggers",
    "ratchet bite",
];

const TEST_OR_TOOL_DOMAIN_GATES: [&str; 9] = [
    "pins",
    "supply-chain",
    "test-counts",
    "lint-workflows",
    "test-hygiene",
    "bite",
    "settings-check",
    "conformance",
    "incidents",
];

fn is_builtin_plugin_gate(gate: &GateConfig) -> bool {
    BUILTIN_PLUGIN_GATE_NAMES.contains(&gate.name.as_str())
        || BUILTIN_PLUGIN_CMD_PREFIXES
            .iter()
            .any(|prefix| gate.command.contains(prefix))
}

fn bite_mutated_paths(fault: &BiteFault) -> Vec<&str> {
    match fault {
        BiteFault::Write { path, .. } => vec![path.as_str()],
        BiteFault::Replace(swaps) | BiteFault::RegexReplace(swaps) => {
            swaps.iter().map(|(p, _, _)| p.as_str()).collect()
        }
        BiteFault::JsonPointer(edits) => edits.iter().map(|(p, _, _)| p.as_str()).collect(),
        BiteFault::Remove(paths) => paths.iter().map(String::as_str).collect(),
        BiteFault::Patch(_) => Vec::new(),
    }
}

fn is_adopt_scaffold_bite(bite: &BiteSpec) -> bool {
    matches!(
        &bite.fault,
        BiteFault::Write { path, .. } if path.starts_with("quality/bites/_ratchet_bite_")
    )
}

fn is_generic_expect_phrase(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.is_empty() || matches!(lower.as_str(), "fail" | "failed" | "error" | "exit code 1")
}

fn bite_expect_hygiene_violation(bite: &BiteSpec) -> Option<String> {
    if is_adopt_scaffold_bite(bite) {
        return None;
    }
    if bite.expect.is_empty() {
        return Some(format!(
            "bite '{}/{}' has empty expect; specify a concrete diagnostic phrase (>= 6 chars)",
            bite.gate, bite.name
        ));
    }
    for exp in &bite.expect {
        let trimmed = exp.trim();
        if is_generic_expect_phrase(trimmed) {
            return Some(format!(
                "bite '{}/{}' uses generic expect = {trimmed:?}; specify a concrete diagnostic phrase (>= 6 chars)",
                bite.gate, bite.name
            ));
        }
        if trimmed.chars().count() < 6 {
            return Some(format!(
                "bite '{}/{}' uses short expect = {trimmed:?} (< 6 chars); specify a concrete diagnostic phrase",
                bite.gate, bite.name
            ));
        }
    }
    None
}

fn audit_bites(root: &Path, cfg: &RatchetConfig, findings: &mut Vec<AuditFinding>) {
    let Ok(bites_cfg) = load_bites_config(root) else {
        return;
    };
    let bites = &bites_cfg.bites;
    if bites.is_empty() {
        return;
    }
    let bit_gates: BTreeSet<&str> = bites.iter().map(|b| b.gate.as_str()).collect();
    for gate in &cfg.gates {
        if matches!(gate.tier.as_str(), "0" | "1")
            && !is_builtin_plugin_gate(gate)
            && !bit_gates.contains(gate.name.as_str())
        {
            findings.push(AuditFinding {
                severity: String::from("warn"),
                message: format!("gate '{}' has no [[bite]] in quality/bites.toml", gate.name),
            });
        }
    }
    for bite in bites {
        if !TEST_OR_TOOL_DOMAIN_GATES.contains(&bite.gate.as_str()) {
            let paths = bite_mutated_paths(&bite.fault);
            if !paths.is_empty()
                && paths
                    .iter()
                    .all(|p| p.starts_with("tests/") || p.starts_with("tools/"))
            {
                findings.push(AuditFinding {
                    severity: String::from("warn"),
                    message: format!(
                        "bite '{}/{}' only mutates files under tests/ or tools/",
                        bite.gate, bite.name
                    ),
                });
            }
        }
        if let Some(msg) = bite_expect_hygiene_violation(bite) {
            findings.push(AuditFinding {
                severity: String::from("error"),
                message: msg,
            });
        }
    }
}

#[must_use]
pub fn run_audit(root: &Path) -> AuditReport {
    let mut findings = Vec::new();
    let cfg_path = root.join(CONFIG_FILENAME);
    let cfg = match RatchetConfig::load(&cfg_path) {
        Ok(loaded) => loaded,
        Err(err) => {
            findings.push(AuditFinding {
                severity: String::from("error"),
                message: err.to_string(),
            });
            return AuditReport {
                ok: false,
                findings,
            };
        }
    };

    if cfg.gates.is_empty() {
        findings.push(AuditFinding {
            severity: String::from("error"),
            message: String::from("ratchet.toml declares no [[gate]] entries"),
        });
    }

    for gate in &cfg.gates {
        if gate.command.trim_start().starts_with('#') {
            findings.push(AuditFinding {
                severity: String::from("error"),
                message: format!(
                    "gate '{}' command starts with '#' and runs as a bash comment no-op",
                    gate.name
                ),
            });
        }
    }

    let manifest_path = root.join("guards/manifest.toml");
    if manifest_path.is_file()
        && let Ok(text) = fs::read_to_string(&manifest_path)
        && let Ok(parsed) = parse_toml(&text)
        && let Some(groups) = parsed.get("group").and_then(TomlValue::as_array)
    {
        let covered: BTreeSet<&str> = cfg
            .guards
            .iter()
            .flat_map(|g| g.paths.iter().map(String::as_str))
            .collect();
        for group in groups {
            if let Some(paths) = group.get("paths").and_then(TomlValue::as_string_list) {
                for p in paths {
                    if !covered.contains(p.as_str()) {
                        findings.push(AuditFinding {
                            severity: String::from("error"),
                            message: format!(
                                "guard path '{p}' from guards/manifest.toml is missing in ratchet.toml"
                            ),
                        });
                    }
                }
            }
        }
    }

    audit_bites(root, &cfg, &mut findings);

    let ok = !findings.iter().any(|f| f.severity == "error");
    AuditReport { ok, findings }
}

#[derive(Debug, Clone, Default)]
pub struct DoctorOptions {
    pub repair_pins: bool,
    pub prune_pins: bool,
    pub repair_locks: bool,
    pub versions_dir: Option<PathBuf>,
    pub bin_cache_dir: Option<PathBuf>,
    pub sibling_roots: Vec<PathBuf>,
}

fn check_stale_locks(root: &Path, repair: bool) -> DoctorCheck {
    let state_dir = root.join(".ratchet");
    let mut stale: Vec<(String, PathBuf)> = Vec::new();
    let pid_path = state_dir.join("ratchetd.pid");
    if pid_path.is_file() && !crate::fleet::pid_file_is_alive(&pid_path) {
        stale.push((String::from("ratchetd.pid"), pid_path));
    }
    for entry in fs::read_dir(state_dir.join("reports"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_file()
            && Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
            && !crate::fleet::pid_file_is_alive(&path)
        {
            stale.push((format!("reports/{name}"), path));
        }
    }
    stale.sort_by(|a, b| a.0.cmp(&b.0));
    if stale.is_empty() {
        return DoctorCheck {
            name: String::from("stale-locks"),
            ok: true,
            detail: String::from("no stale lock or pid files"),
        };
    }
    let labels: Vec<String> = stale.iter().map(|(label, _)| label.clone()).collect();
    if repair {
        for (_, path) in stale {
            let _ = fs::remove_file(path);
        }
        return DoctorCheck {
            name: String::from("stale-locks"),
            ok: true,
            detail: format!("reaped stale lock/pid files: [{}]", labels.join(", ")),
        };
    }
    DoctorCheck {
        name: String::from("stale-locks"),
        ok: false,
        detail: format!(
            "stale lock/pid files: [{}]; run `ratchet doctor --repair-locks` to remove",
            labels.join(", ")
        ),
    }
}

fn resolve_cache_dir(env_val: Option<&str>, home: Option<&str>, leaf: &str) -> PathBuf {
    if let Some(dir) = env_val.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    home.map(str::trim).filter(|s| !s.is_empty()).map_or_else(
        || PathBuf::from(".ratchet").join(leaf),
        |h| PathBuf::from(h).join(".ratchet").join(leaf),
    )
}

fn default_bin_cache_dir() -> PathBuf {
    let env_dir = std::env::var("RATCHET_BIN_CACHE_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_cache_dir(env_dir.as_deref(), home.as_deref(), "bin")
}

fn read_pinned_version(repo_root: &Path) -> Option<String> {
    if let Ok(toml_text) = fs::read_to_string(repo_root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&toml_text)
        && let Some(project) = parsed.get("project")
        && let Some(ver) = project
            .get("pin")
            .or_else(|| project.get("ratchet_version"))
            .or_else(|| project.get("version"))
            .and_then(TomlValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('<'))
    {
        return Some(ver.to_owned());
    }
    if let Ok(binding) = fs::read_to_string(repo_root.join("docs/process/binding.md")) {
        for line in binding.lines() {
            if let Some(rest) = line.trim().strip_prefix("- Ratchet plugin:")
                && let Some(ver) = rest
                    .split_whitespace()
                    .next()
                    .filter(|s| !s.is_empty() && !s.starts_with('<'))
            {
                return Some(ver.to_owned());
            }
        }
    }
    None
}

fn check_pin_cache(root: &Path, versions_dir: &Path, bin_cache_dir: &Path) -> DoctorCheck {
    let Some(pinned) = read_pinned_version(root) else {
        return DoctorCheck {
            name: String::from("pin-cache"),
            ok: true,
            detail: String::from("no version pin configured"),
        };
    };
    if pinned == crate::VERSION {
        return DoctorCheck {
            name: String::from("pin-cache"),
            ok: true,
            detail: format!("pin {pinned} matches running ratchet {}", crate::VERSION),
        };
    }
    if bin_cache_dir.join(&pinned).exists() || versions_dir.join(&pinned).exists() {
        return DoctorCheck {
            name: String::from("pin-cache"),
            ok: true,
            detail: format!("pin {pinned} cached"),
        };
    }
    DoctorCheck {
        name: String::from("pin-cache"),
        ok: false,
        detail: format!(
            "pinned version {pinned} missing from {} and {}",
            versions_dir.display(),
            bin_cache_dir.display()
        ),
    }
}

fn find_repair_target(
    pinned: Option<&str>,
    versions_dir: &Path,
    bin_cache_dir: &Path,
    active_plugin_dir: Option<&Path>,
) -> Option<PathBuf> {
    let target_ver = pinned.unwrap_or(crate::VERSION);
    let ver_dir = versions_dir.join(target_ver);
    if ver_dir.is_dir() {
        return Some(ver_dir);
    }
    let bin_dir = bin_cache_dir.join(target_ver);
    if bin_dir.is_dir() {
        return Some(bin_dir);
    }
    if target_ver == crate::VERSION {
        return active_plugin_dir
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf);
    }
    None
}

fn repair_plugin_pin(
    root: &Path,
    versions_dir: &Path,
    bin_cache_dir: &Path,
    active_plugin_dir: Option<&Path>,
) -> DoctorCheck {
    let Some(dirs) = git_dirs(root) else {
        return DoctorCheck {
            name: String::from("repair-pins"),
            ok: false,
            detail: String::from("not a git repository; cannot locate git common dir"),
        };
    };
    let pointer = dirs.common_dir.join("ratchet-plugin");
    if let Ok(raw) = fs::read_to_string(&pointer) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
            return DoctorCheck {
                name: String::from("repair-pins"),
                ok: true,
                detail: format!("ratchet-plugin pointer valid ({trimmed})"),
            };
        }
    }
    let pinned = read_pinned_version(root);
    let Some(target) = find_repair_target(
        pinned.as_deref(),
        versions_dir,
        bin_cache_dir,
        active_plugin_dir,
    ) else {
        return DoctorCheck {
            name: String::from("repair-pins"),
            ok: false,
            detail: format!(
                "cannot repair {}: no matching cached plugin directory found",
                pointer.display()
            ),
        };
    };
    let written = fs::write(&pointer, format!("{}\n", target.display()));
    DoctorCheck {
        name: String::from("repair-pins"),
        ok: written.is_ok(),
        detail: match written {
            Ok(()) => format!("repaired {} -> {}", pointer.display(), target.display()),
            Err(err) => format!("failed writing {}: {err}", pointer.display()),
        },
    }
}

fn collect_pins_under(dir: &Path, protected: &mut BTreeSet<String>) {
    if let Some(pin) = read_pinned_version(dir) {
        protected.insert(pin);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Some(pin) = read_pinned_version(&path)
        {
            protected.insert(pin);
        }
    }
}

fn prune_unreferenced_pins(
    root: &Path,
    versions_dir: &Path,
    sibling_roots: &[PathBuf],
) -> DoctorCheck {
    let mut protected = BTreeSet::new();
    protected.insert(String::from(crate::VERSION));
    if let Some(pin) = read_pinned_version(root) {
        protected.insert(pin);
    }
    for dir in root
        .parent()
        .into_iter()
        .chain(sibling_roots.iter().map(PathBuf::as_path))
    {
        collect_pins_under(dir, &mut protected);
    }
    let protected_list: Vec<String> = protected.iter().cloned().collect();
    let Ok(entries) = fs::read_dir(versions_dir) else {
        return DoctorCheck {
            name: String::from("prune-pins"),
            ok: true,
            detail: format!(
                "versions dir {} absent; protected: [{}]",
                versions_dir.display(),
                protected_list.join(", ")
            ),
        };
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    let mut pruned = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if name.is_empty() || protected.contains(&name) {
            continue;
        }
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        let _ = removed.map(|()| pruned.push(name));
    }
    DoctorCheck {
        name: String::from("prune-pins"),
        ok: true,
        detail: format!(
            "pruned: [{}]; protected: [{}]",
            pruned.join(", "),
            protected_list.join(", ")
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let items = self
            .checks
            .iter()
            .map(|c| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(c.name.clone())),
                    (String::from("ok"), JsonValue::Bool(c.ok)),
                    (String::from("detail"), JsonValue::Str(c.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("checks"), JsonValue::Array(items)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let tag = if c.ok { "OK" } else { "FAIL" };
            let _ = writeln!(out, "[{tag}] {}: {}", c.name, c.detail);
        }
        out
    }
}

#[must_use]
pub fn run_doctor_with_options(
    root: &Path,
    executor: &dyn CommandExecutor,
    opts: &DoctorOptions,
) -> DoctorReport {
    let mut checks = Vec::new();
    let git_out = executor.run_program("git", &["--version"], root);
    checks.push(DoctorCheck {
        name: String::from("git"),
        ok: git_out.exit_code == 0,
        detail: if git_out.exit_code == 0 {
            git_out.stdout.trim().to_owned()
        } else {
            String::from("git not found")
        },
    });
    let cfg_path = root.join(CONFIG_FILENAME);
    let (cfg_ok, cfg_detail, has_guards) = match RatchetConfig::load(&cfg_path) {
        Ok(c) => (
            true,
            format!(
                "schema v{} ({} gates)",
                c.project.schema_version,
                c.gates.len()
            ),
            !c.guards.is_empty(),
        ),
        Err(err) => (false, err.to_string(), false),
    };
    checks.push(DoctorCheck {
        name: String::from("ratchet.toml"),
        ok: cfg_ok,
        detail: cfg_detail,
    });
    let manifest_exists = root.join("guards/manifest.toml").is_file();
    checks.push(DoctorCheck {
        name: String::from("guards"),
        ok: has_guards || manifest_exists,
        detail: if has_guards {
            String::from("configured in ratchet.toml")
        } else if manifest_exists {
            String::from("configured in legacy guards/manifest.toml")
        } else {
            String::from("no guard rules found")
        },
    });
    checks.push(DoctorCheck {
        name: String::from("binary"),
        ok: true,
        detail: format!("ratchet {} ({})", crate::VERSION, crate::TARGET),
    });

    let versions_dir = opts
        .versions_dir
        .clone()
        .unwrap_or_else(crate::fleet::default_versions_dir);
    let bin_cache_dir = opts
        .bin_cache_dir
        .clone()
        .unwrap_or_else(default_bin_cache_dir);
    checks.push(check_pin_cache(root, &versions_dir, &bin_cache_dir));
    checks.push(check_stale_locks(root, opts.repair_locks));

    if opts.repair_pins {
        let active = std::env::var("RATCHET_PLUGIN_ROOT")
            .or_else(|_| std::env::var("CLAUDE_PLUGIN_ROOT"))
            .ok()
            .map(PathBuf::from);
        checks.push(repair_plugin_pin(
            root,
            &versions_dir,
            &bin_cache_dir,
            active.as_deref(),
        ));
    }
    if opts.prune_pins {
        checks.push(prune_unreferenced_pins(
            root,
            &versions_dir,
            &opts.sibling_roots,
        ));
    }

    let ok = checks.iter().all(|c| c.ok);
    DoctorReport { ok, checks }
}

#[must_use]
pub fn run_doctor(root: &Path, executor: &dyn CommandExecutor) -> DoctorReport {
    run_doctor_with_options(root, executor, &DoctorOptions::default())
}

fn count_owed_items(root: &Path) -> usize {
    let owed_path = root.join("quality/owed.toml");
    let Ok(text) = fs::read_to_string(&owed_path) else {
        return 0;
    };
    let Ok(parsed) = parse_toml(&text) else {
        return 0;
    };
    parsed
        .get("owed")
        .and_then(TomlValue::as_array)
        .map_or(0, <[TomlValue]>::len)
}

fn flatten_json_numbers(prefix: &str, val: &JsonValue, out: &mut BTreeMap<String, f64>) {
    if let Some(n) = val.as_f64()
        && n.is_finite()
        && !prefix.is_empty()
    {
        out.insert(prefix.to_owned(), n);
    } else if let JsonValue::Object(entries) = val {
        for (k, v) in entries {
            let next = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            flatten_json_numbers(&next, v, out);
        }
    }
}

fn load_measured_coverage(root: &Path) -> BTreeMap<String, f64> {
    let mut measured = BTreeMap::new();
    for rel in [
        ".ratchet/coverage-actual.json",
        ".ratchet/status-metrics.json",
    ] {
        if let Ok(text) = fs::read_to_string(root.join(rel))
            && let Ok(val) = parse_json(&text)
        {
            flatten_json_numbers("", &val, &mut measured);
            if !measured.is_empty() {
                return measured;
            }
        }
    }
    for rel in [".ratchet/telemetry.jsonl", ".ratchet/timing.jsonl"] {
        let Ok(text) = fs::read_to_string(root.join(rel)) else {
            continue;
        };
        for line in text.lines().rev() {
            if let Ok(val) = parse_json(line.trim())
                && (val.get("coverage").is_some()
                    || val.get("coverage_pct").is_some()
                    || val.get("kind").and_then(JsonValue::as_str) == Some("coverage"))
            {
                flatten_json_numbers("", &val, &mut measured);
                if !measured.is_empty() {
                    return measured;
                }
            }
        }
    }
    measured
}

fn lookup_measured_coverage(
    measured: &BTreeMap<String, f64>,
    candidates: &[String],
) -> Option<f64> {
    candidates.iter().find_map(|k| measured.get(k).copied())
}

fn collect_coverage_headroom_warnings(root: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(root.join("quality/thresholds.toml")) else {
        return Vec::new();
    };
    let Ok(parsed) = parse_toml(&text) else {
        return Vec::new();
    };
    let mut targets: Vec<(String, Vec<String>, f64)> = Vec::new();
    for group in crate::quality_ops::load_coverage_groups(&parsed) {
        let leaf = group.key.rsplit('.').next().unwrap_or(&group.key);
        for (metric, threshold) in [("line", group.line), ("branch", group.branch)] {
            if let Some(t) = threshold {
                let mut keys = vec![
                    format!("{}.{metric}", group.key),
                    format!("coverage.{}.{metric}", group.key),
                    format!("{leaf}.{metric}"),
                    format!("coverage.{leaf}.{metric}"),
                ];
                if metric == "line" {
                    keys.push(group.key.clone());
                    keys.push(format!("coverage.{leaf}"));
                    keys.push(leaf.to_owned());
                    keys.push(String::from("coverage_pct"));
                    keys.push(String::from("coverage"));
                }
                targets.push((format!("{}.{metric}", group.key), keys, t));
            }
        }
    }
    if let Some(cov) = parsed.get("coverage").and_then(TomlValue::as_table) {
        for (k, v) in cov {
            if let Some(t) = v.as_f64() {
                targets.push((
                    format!("coverage.{k}"),
                    vec![
                        format!("coverage.{k}"),
                        k.clone(),
                        String::from("coverage_pct"),
                        String::from("coverage"),
                    ],
                    t,
                ));
            }
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }
    let measured = load_measured_coverage(root);
    if measured.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    for (label, candidates, threshold) in targets {
        if let Some(actual) = lookup_measured_coverage(&measured, &candidates)
            && actual - threshold >= 0.5
        {
            warnings.push(format!(
                "coverage headroom: {label} measured {actual:.1}% exceeds threshold {threshold:.1}% by +{:.1}%",
                actual - threshold
            ));
        }
    }
    warnings
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    pub project: String,
    pub schema_version: u32,
    pub branch: String,
    pub tier0_gates: usize,
    pub tier1_gates: usize,
    pub tier2_gates: usize,
    pub off_ci_gates: usize,
    pub guards: usize,
    pub owed: usize,
    pub warnings: Vec<String>,
}

impl StatusReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let warnings = self.warnings.iter().cloned().map(JsonValue::Str).collect();
        JsonValue::Object(vec![
            (
                String::from("project"),
                JsonValue::Str(self.project.clone()),
            ),
            (
                String::from("schema_version"),
                JsonValue::U64(u64::from(self.schema_version)),
            ),
            (String::from("branch"), JsonValue::Str(self.branch.clone())),
            (
                String::from("tier0_gates"),
                JsonValue::U64(self.tier0_gates as u64),
            ),
            (
                String::from("tier1_gates"),
                JsonValue::U64(self.tier1_gates as u64),
            ),
            (
                String::from("tier2_gates"),
                JsonValue::U64(self.tier2_gates as u64),
            ),
            (
                String::from("off_ci_gates"),
                JsonValue::U64(self.off_ci_gates as u64),
            ),
            (String::from("guards"), JsonValue::U64(self.guards as u64)),
            (String::from("owed"), JsonValue::U64(self.owed as u64)),
            (String::from("warnings"), JsonValue::Array(warnings)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = format!(
            "project: {} (schema v{})\nbranch: {}\ngates: tier0={} tier1={} tier2={} off-ci={}\nguards: {}\nowed: {}\n",
            self.project,
            self.schema_version,
            self.branch,
            self.tier0_gates,
            self.tier1_gates,
            self.tier2_gates,
            self.off_ci_gates,
            self.guards,
            self.owed,
        );
        for warning in &self.warnings {
            let _ = writeln!(out, "warning: {warning}");
        }
        out
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn run_status(root: &Path) -> Result<StatusReport, String> {
    let branch = git_dirs(root)
        .and_then(|d| read_head(&d.git_dir))
        .and_then(|h| h.branch().map(str::to_owned))
        .unwrap_or_else(|| String::from("detached"));
    let owed = count_owed_items(root);
    let warnings = collect_coverage_headroom_warnings(root);
    let config_path = root.join(CONFIG_FILENAME);
    if config_path.is_file() {
        let cfg = RatchetConfig::load(&config_path).map_err(|e| e.to_string())?;
        let count_tier = |t: &str| cfg.gates.iter().filter(|g| g.tier == t).count();
        return Ok(StatusReport {
            project: cfg.project.name,
            schema_version: cfg.project.schema_version,
            branch,
            tier0_gates: count_tier("0"),
            tier1_gates: count_tier("1"),
            tier2_gates: count_tier("2"),
            off_ci_gates: count_tier("off-ci"),
            guards: cfg.guards.len(),
            owed,
            warnings,
        });
    }
    let binding_path = root.join(BINDING_REL);
    let manifest_path = root.join("guards/manifest.toml");
    if !binding_path.is_file() && !manifest_path.is_file() && git_dirs(root).is_none() {
        return Err(format!(
            "no {CONFIG_FILENAME} or {BINDING_REL} found in {}",
            root.display()
        ));
    }
    let binding_text = fs::read_to_string(&binding_path).unwrap_or_default();
    let gate_rows = parse_binding_gate_rows(&binding_text);
    let count_tier = |t: &str| gate_rows.iter().filter(|g| g.tier == t).count();
    let guards = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|t| parse_toml(&t).ok())
        .and_then(|tbl| {
            tbl.get("group")
                .and_then(TomlValue::as_array)
                .map(<[TomlValue]>::len)
        })
        .unwrap_or(0);
    let project = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_owned();
    Ok(StatusReport {
        project,
        schema_version: 0,
        branch,
        tier0_gates: count_tier("0"),
        tier1_gates: count_tier("1"),
        tier2_gates: count_tier("2"),
        off_ci_gates: count_tier("off-ci"),
        guards,
        owed,
        warnings,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisputeRecord {
    pub slug: String,
    pub path: String,
    pub status: String,
    pub title: String,
}

#[must_use]
pub fn list_disputes(root: &Path) -> Vec<DisputeRecord> {
    let dir = root.join("docs/disputes");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let slug = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let title = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("# ").map(str::to_owned))
            .unwrap_or_else(|| slug.clone());
        let status = text
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("- Status:")
                    .map(|v| v.trim().to_ascii_lowercase())
            })
            .unwrap_or_else(|| String::from("open"));
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        out.push(DisputeRecord {
            slug,
            path: rel,
            status,
            title,
        });
    }
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn create_dispute(root: &Path, slug: &str, reason: &str) -> Result<PathBuf, String> {
    let clean_slug: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if clean_slug.trim_matches('-').is_empty() {
        return Err(String::from(
            "dispute slug must contain alphanumeric characters",
        ));
    }
    let dir = root.join("docs/disputes");
    fs::create_dir_all(&dir).map_err(io_err)?;
    let next_num = list_disputes(root).len() + 1;
    let file_path = dir.join(format!("{next_num:04}-{clean_slug}.md"));
    let body = format!(
        "# Dispute: {clean_slug}\n\n- Status: open\n- Raised by: agent\n\n## Reason\n\n{reason}\n\n## Resolution\n\nPending owner decision.\n"
    );
    fs::write(&file_path, body).map_err(io_err)?;
    Ok(file_path)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        BiteFault, BiteOptions, CheckFilter, CommandExecutor, CommandOutput, MergeReadyOptions,
        MergeReadyReport, SystemExecutor, create_dispute, evaluate_merge_ready,
        evaluate_merge_ready_with_options, filter_changed_bites, list_disputes, load_bites,
        load_config_or_manifest, merge_bite_timings, recommend_next, run_audit, run_bites,
        run_bites_with_options, run_doctor, run_gates, run_status, run_watch_ci,
    };
    use crate::config::{CONFIG_FILENAME, RatchetConfig};

    struct MockExecutor {
        responses: RefCell<VecDeque<CommandOutput>>,
    }

    impl MockExecutor {
        fn new(items: Vec<CommandOutput>) -> Self {
            Self {
                responses: RefCell::new(items.into()),
            }
        }

        fn next(&self) -> CommandOutput {
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or(CommandOutput {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 1,
                })
        }
    }

    impl CommandExecutor for MockExecutor {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            self.next()
        }

        fn run_program(&self, _program: &str, _args: &[&str], _cwd: &Path) -> CommandOutput {
            self.next()
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-runner-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn sample_config() -> RatchetConfig {
        let src = r#"
[project]
name = "demo"
ratchet_version = "0.28.1"
schema_version = 1
lifecycle = "draft"
merge = "agent"

[[gate]]
name = "lint"
question = "lint"
tier = "0"
command = "echo lint"
timeout_seconds = 1

[[gate]]
name = "test"
question = "test"
tier = "1"
command = "echo test"
timeout_seconds = 10

[[gate]]
name = "fuzz"
question = "fuzz"
tier = "2"
command = "echo fuzz"

[[gate]]
name = "drill"
question = "drill"
tier = "off-ci"
command = "echo drill"

[ceilings]
tier0_seconds = 0.01
tier1_seconds = 60.0

[ceilings.per_gate]
lint = 0.01

[[guard]]
name = "harness"
mode = "deny"
paths = [".claude/**"]
"#;
        RatchetConfig::parse(src).unwrap_or_default()
    }

    #[test]
    fn system_executor_runs_shell_and_handles_missing_binary() {
        let dir = temp_dir("sysexec");
        let exec = SystemExecutor;
        let ok = exec.run_shell("echo hello", &dir);
        assert_eq!(ok.exit_code, 0);
        assert_eq!(ok.stdout.trim(), "hello");

        let missing = exec.run_program("nonexistent-ratchet-binary-xyz", &[], &dir);
        assert_eq!(missing.exit_code, 127);
        assert_ne!(missing.stderr, "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_gates_checks_tiers_filters_ceilings_and_json() {
        let dir = temp_dir("gates");
        let cfg = sample_config();
        let mock = MockExecutor::new(vec![
            CommandOutput {
                exit_code: 0,
                stdout: String::from("ok"),
                stderr: String::new(),
                duration_ms: 50,
            },
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("test failed"),
                duration_ms: 5,
            },
        ]);
        let report = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0"), String::from("1")],
                ..CheckFilter::default()
            },
            &mock,
        );
        assert!(!report.passed);
        assert_eq!(report.results.len(), 2);
        assert!(report.results[0].over_ceiling);
        assert_eq!(report.ceiling_warnings.len(), 2);
        assert!(report.to_json().contains("\"passed\":false"));
        let txt = report.format_text();
        assert!(txt.contains("[PASS] tier 0 lint"));
        assert!(txt.contains("[FAIL] tier 1 test"));
        assert!(txt.contains("test failed"));
        assert!(txt.contains("WARN:"));
        let telemetry_events = crate::telemetry::ingest_repo_local(&dir, "demo");
        assert!(telemetry_events.len() >= 2);

        let single = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                gate: Some(String::from("drill")),
                ..CheckFilter::default()
            },
            &MockExecutor::new(vec![]),
        );
        assert!(single.passed);
        assert_eq!(single.results.len(), 1);
        assert!(single.format_text().contains("ratchet check: ok"));

        let deep = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![
                    String::from("off-ci"),
                    String::from("2"),
                    String::from("1"),
                    String::from("0"),
                ],
                ..CheckFilter::default()
            },
            &MockExecutor::new(vec![]),
        );
        assert_eq!(deep.results[0].name, "lint");
        assert_eq!(deep.results[2].name, "fuzz");
        assert_eq!(deep.results[3].name, "drill");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_gates_supports_gate_list_fail_fast_and_telemetry() {
        let dir = temp_dir("gates-ff");
        let cfg = sample_config();
        let subset = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                gates: vec![String::from("lint"), String::from("fuzz")],
                ..CheckFilter::default()
            },
            &MockExecutor::new(vec![]),
        );
        assert!(subset.passed);
        assert_eq!(subset.results.len(), 2);
        assert_eq!(subset.results[0].name, "lint");
        assert_eq!(subset.results[1].name, "fuzz");

        let ff_mock = MockExecutor::new(vec![
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("lint failed"),
                duration_ms: 5,
            },
            CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 5,
            },
        ]);
        let ff_report = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0"), String::from("1")],
                fail_fast: true,
                ..CheckFilter::default()
            },
            &ff_mock,
        );
        assert!(!ff_report.passed);
        assert_eq!(ff_report.results.len(), 1);
        assert_eq!(ff_report.results[0].name, "lint");

        let mut unnamed_cfg = cfg;
        unnamed_cfg.project.name.clear();
        let _ = run_gates(
            &unnamed_cfg,
            &dir,
            &CheckFilter {
                gate: Some(String::from("lint")),
                ..CheckFilter::default()
            },
            &MockExecutor::new(vec![]),
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_bites_exercises_all_fault_kinds_list_and_verdicts() {
        let dir = temp_dir("bites");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("quality/bites"));
        let _ = fs::create_dir_all(dir.join(".git"));
        let _ = fs::write(dir.join("src/app.txt"), "clean\n");
        let _ = fs::write(dir.join("src/drop.txt"), "bye\n");
        let _ = fs::write(
            dir.join("quality/bites/a.patch"),
            "diff --git a/src/app.txt b/src/app.txt\n--- a/src/app.txt\n+++ b/src/app.txt\n@@ -1 +1 @@\n-clean\n+patched\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            r#"
[[bite]]
gate = "lint"
name = "w1"
expect = "bad-diagnostic"
forbid = ["never-seen"]
write = { path = "src/new.txt", content = ["a", "b"] }

[[bite]]
gate = "lint"
name = "r1"
expect = ["oops-lint"]
forbid = ["secret"]
replace = { path = "src/app.txt", old = "clean", new = "dirty" }

[[bite]]
gate = "lint"
name = "rm1"
expect = "removed-file"
remove = ["src/drop.txt"]

[[bite]]
gate = "lint"
name = "p1"
expect = "patch-failed"
allow_crash = true
patch = "quality/bites/a.patch"

[[bite]]
gate = "missing"
name = "m1"
expect = "missing-gate"
write = { path = "src/x.txt", content = "x" }
"#,
        );
        let cfg = sample_config();
        let listed = run_bites(&cfg, &dir, Some("lint"), true, &MockExecutor::new(vec![]));
        assert!(listed.is_ok());
        let listed_rep = listed.ok();
        assert_eq!(listed_rep.as_ref().map(|r| r.outcomes.len()), Some(4));
        assert!(
            listed_rep
                .map_or_default(|r| r.format_text())
                .contains("ratchet bite: ok")
        );

        let mock = MockExecutor::new(vec![
            CommandOutput {
                exit_code: 1,
                stdout: String::from("bad-diagnostic"),
                stderr: String::new(),
                duration_ms: 1,
            },
            CommandOutput {
                exit_code: 1,
                stdout: String::from("oops-lint secret"),
                stderr: String::new(),
                duration_ms: 1,
            },
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("Traceback (most recent call last)"),
                duration_ms: 1,
            },
            CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            },
        ]);
        let run = run_bites(&cfg, &dir, None, false, &mock);
        assert!(run.is_ok());
        let run_rep = run.ok();
        assert_eq!(run_rep.as_ref().map(|r| r.passed), Some(false));
        let outcomes = run_rep.as_ref().map_or(&[][..], |r| r.outcomes.as_slice());
        assert!(outcomes[0].passed);
        assert!(!outcomes[1].passed);
        assert!(!outcomes[2].passed);
        assert!(!outcomes[3].passed);
        assert!(!outcomes[4].passed);
        assert!(
            run_rep
                .map_or_default(|r| r.format_text())
                .contains("[MISS]")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_bites_reports_fault_setup_and_diagnostic_errors() {
        let dir = temp_dir("bites-err");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("src/app.txt"), "clean\n");
        let cfg = sample_config();

        let _ = fs::create_dir_all(dir.join("quality/bites"));
        let _ = fs::write(dir.join("quality/bites/nongit.patch"), "diff\n");
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            r#"
[[bite]]
gate = "lint"
name = "missing-diag"
expect = "wanted"
replace = [{ path = "src/app.txt", old = "notfound", new = "x" }]

[[bite]]
gate = "lint"
name = "bad-patch"
expect = "patch-failed"
patch = "quality/bites/missing.patch"

[[bite]]
gate = "lint"
name = "nongit-patch"
expect = "patch-failed"
patch = "quality/bites/nongit.patch"

[[bite]]
gate = "lint"
name = "no-match-diag"
expect = "wanted"
write = { path = "src/x.txt", content = "x" }

[[bite]]
gate = "lint"
name = "missing-file-replace"
expect = "replace-failed"
replace = { path = "src/missing.txt", old = "a", new = "b" }

[[bite]]
gate = "lint"
name = "remove-missing"
expect = "remove-failed"
remove = ["src/never-existed.txt"]

[[bite]]
gate = "lint"
name = "crash-diag"
expect = "crash-expected"
write = { path = "src/crash.txt", content = "c" }
"#,
        );
        let run2 = run_bites(
            &cfg,
            &dir,
            None,
            false,
            &MockExecutor::new(vec![
                CommandOutput {
                    exit_code: 1,
                    stdout: String::from("ok"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
                CommandOutput {
                    exit_code: 1,
                    stdout: String::from("other"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
                CommandOutput {
                    exit_code: 1,
                    stdout: String::from("panicked at main"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
            ]),
        );
        assert!(run2.is_ok());
        let run2_rep = run2.ok();
        assert_eq!(run2_rep.as_ref().map(|r| r.passed), Some(false));
        let run2_outcomes = run2_rep.as_ref().map_or(&[][..], |r| r.outcomes.as_slice());
        assert_eq!(run2_outcomes.len(), 7);
        assert!(run2_outcomes[5].detail.contains("no file matches"));

        for bad_bite in [
            "bad = [\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nwrite = { content = \"a\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nwrite = { path = \"a\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nwrite = { path = \"a\", content = 1 }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nreplace = 1\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nreplace = []\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nreplace = { old = \"a\", new = \"b\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nreplace = { path = \"a\", new = \"b\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nreplace = { path = \"a\", old = \"b\" }\n",
        ] {
            let _ = fs::write(dir.join("quality/bites.toml"), bad_bite);
            assert!(load_bites(&dir).is_err());
        }
        let _ = fs::write(dir.join("quality/bites.toml"), "other = 1\n");
        assert_eq!(load_bites(&dir), Ok(vec![]));
        let _ = fs::write(dir.join("quality/bites.toml"), "bite = [1]\n");
        assert_eq!(load_bites(&dir), Ok(vec![]));
        let _ = fs::write(dir.join("quality/bites.toml"), "bad = [\n");
        assert!(run_bites(&cfg, &dir, None, false, &MockExecutor::new(vec![])).is_err());
        let _ = fs::remove_file(dir.join("quality/bites.toml"));
        assert_eq!(load_bites(&dir), Ok(vec![]));
        assert_eq!(BiteFault::Remove(vec![]).kind(), "remove");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_ready_watch_ci_next_audit_doctor_status_and_disputes() {
        let dir = temp_dir("commands");
        let cfg = sample_config();

        let mr_ok = evaluate_merge_ready(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 0,
                stdout: String::from("src/app.rs\n"),
                stderr: String::new(),
                duration_ms: 1,
            }]),
        );
        assert!(mr_ok.ready);
        assert!(mr_ok.format_text().contains("agent-merge-ready"));
        assert!(mr_ok.to_json().contains("\"ready\":true"));

        let mut owner_cfg = cfg.clone();
        owner_cfg.project.merge = String::from("owner");
        owner_cfg.gates.clear();
        let mr_block = evaluate_merge_ready(
            &owner_cfg,
            &dir,
            "main",
            "HEAD",
            &MockExecutor::new(vec![
                CommandOutput {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: String::from("err"),
                    duration_ms: 1,
                },
                CommandOutput {
                    exit_code: 0,
                    stdout: String::from(".claude/settings.json\n"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
            ]),
        );
        assert!(!mr_block.ready);
        assert_eq!(mr_block.reasons.len(), 3);
        assert!(mr_block.format_text().contains("owner-review-required"));

        let ci_fail = run_watch_ci(
            Some("feat"),
            Some("owner/repo"),
            &dir,
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("no auth"),
                duration_ms: 1,
            }]),
        );
        assert!(!ci_fail.ok);
        let ci_empty = run_watch_ci(None, None, &dir, &MockExecutor::new(vec![]));
        assert!(ci_empty.ok);
        assert!(ci_empty.message.contains("no workflow runs"));
        let ci_ok = run_watch_ci(
            None,
            None,
            &dir,
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 0,
                stdout: String::from("completed success ci\n"),
                stderr: String::new(),
                duration_ms: 1,
            }]),
        );
        assert!(ci_ok.ok);
        assert!(ci_ok.message.contains("completed success"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn next_audit_doctor_status_and_disputes_cover_states() {
        let dir = temp_dir("state-cmds");
        let cfg = sample_config();
        let mut owner_cfg = cfg.clone();
        owner_cfg.project.ratchet_version = String::from(crate::VERSION);
        owner_cfg.gates.clear();

        assert!(recommend_next(&dir).format_text().contains("adopt ratchet"));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| lint | ruff | 0 | `x` | `just lint` |\n",
        );
        assert!(recommend_next(&dir).action.contains("migrate"));

        let doc_fail = run_doctor(
            &dir,
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }]),
        );
        assert!(!doc_fail.ok);
        assert!(doc_fail.format_text().contains("[FAIL]"));
        assert!(doc_fail.to_json().contains("\"ok\":false"));
        assert!(!run_audit(&dir).ok);
        assert!(
            run_audit(&dir)
                .format_text()
                .contains("ratchet audit: failed")
        );
        let empty_status_dir = temp_dir("status-empty");
        assert!(run_status(&empty_status_dir).is_err());
        let _ = fs::write(empty_status_dir.join(CONFIG_FILENAME), "bad = [\n");
        assert!(run_status(&empty_status_dir).is_err());
        let _ = fs::remove_dir_all(&empty_status_dir);
        let _ = fs::create_dir_all(dir.join("guards"));
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "[[group]]\nname = \"g\"\npaths = [\"guards/**\"]\n",
        );
        assert_eq!(run_status(&dir).ok().map(|s| s.guards), Some(1));
        let _ = fs::remove_dir_all(dir.join("guards"));

        let _ = fs::write(dir.join(CONFIG_FILENAME), cfg.to_toml());
        assert_eq!(
            run_status(&dir).ok().map(|s| s.branch),
            Some(String::from("detached"))
        );
        let _ = fs::create_dir_all(dir.join(".git"));
        let _ = fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n");
        assert!(recommend_next(&dir).action.contains("feature branch"));

        let _ = fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feat/x\n");
        assert_eq!(recommend_next(&dir).action, "ratchet check");

        let _ = fs::create_dir_all(dir.join("docs/features/auth"));
        assert!(recommend_next(&dir).action.contains("auth"));
        let _ = fs::remove_dir_all(dir.join("docs/features"));

        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("quality/owed.toml"), "invalid = [\n");
        assert_eq!(recommend_next(&dir).action, "ratchet check");
        let _ = fs::write(dir.join("quality/owed.toml"), "[[owed]]\nrule = \"x\"\n");
        assert!(recommend_next(&dir).action.contains("owed"));

        assert!(create_dispute(&dir, "---", "bad").is_err());
        let created = create_dispute(&dir, "Gate Flake", "False positive on lint");
        assert!(created.is_ok());
        let _ = fs::write(
            dir.join("docs/disputes/0002-plain.md"),
            "body without headers\n",
        );
        let _ = fs::create_dir_all(dir.join("docs/disputes/unreadable.md"));
        assert_eq!(list_disputes(&dir).len(), 2);
        assert!(recommend_next(&dir).action.contains("dispute"));

        let st = run_status(&dir);
        assert!(st.is_ok());
        let st_val = st.ok();
        assert_eq!(
            st_val.as_ref().map(|s| (s.branch.as_str(), s.owed)),
            Some(("feat/x", 1))
        );
        assert!(
            st_val
                .as_ref()
                .map_or_default(super::StatusReport::to_json)
                .contains("\"project\":\"demo\"")
        );
        assert!(
            st_val
                .map_or_default(|s| s.format_text())
                .contains("tier0=1")
        );

        let _ = fs::create_dir_all(dir.join("guards"));
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "[[group]]\nname = \"ok\"\npaths = [\".claude/**\"]\n[[group]]\nname = \"extra\"\npaths = [\"secret/**\"]\n[[group]]\nname = \"nopaths\"\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nwrite = { path = \"x\", content = \"y\" }\n",
        );
        let audit_err = run_audit(&dir);
        assert!(!audit_err.ok);
        assert!(audit_err.to_json().contains("secret/**"));
        assert!(audit_err.format_text().contains("[warn]"));

        let _ = fs::remove_file(dir.join("guards/manifest.toml"));
        let _ = fs::write(dir.join("quality/bites.toml"), "bad = [\n");
        assert!(run_bites(&cfg, &dir, None, false, &MockExecutor::new(vec![])).is_err());
        let _ = fs::remove_file(dir.join("quality/bites.toml"));
        assert!(run_audit(&dir).ok);

        let _ = fs::write(dir.join(CONFIG_FILENAME), owner_cfg.to_toml());
        assert!(!run_audit(&dir).ok);

        let doc_ok = run_doctor(
            &dir,
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 0,
                stdout: String::from("git version 2.40\n"),
                stderr: String::new(),
                duration_ms: 1,
            }]),
        );
        assert!(doc_ok.ok);

        let _ = fs::write(
            dir.join(CONFIG_FILENAME),
            "[project]\nname = \"nog\"\nschema_version = 1\n",
        );
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "[[group]]\nname = \"g\"\npaths = [\"a\"]\n",
        );
        let doc_legacy = run_doctor(&dir, &MockExecutor::new(vec![]));
        assert!(doc_legacy.ok);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_ready_verifies_out_of_band_review_attestation_and_fails_closed() {
        use super::{MergeReadyOptions, evaluate_merge_ready_with_options};
        use crate::attest::{
            IDENTITY_LOCAL_REVIEWER, ReviewSignOptions, SCHEME_ED25519, review_attestation_path,
            sign_review_attestation, write_keypair,
        };

        let dir = temp_dir("mr-attest");
        let att_dir = dir.join("attestations");
        let seed = [5u8; 32];
        let key_path = att_dir.join("reviewer.key");
        let pub_path = att_dir.join("reviewer.pub");
        let _ = write_keypair(&key_path, &pub_path, &seed, true);

        let commit_sha = "1111111111111111111111111111111111111111";
        let tree_hash = "2222222222222222222222222222222222222222";
        let att = sign_review_attestation(&ReviewSignOptions {
            repo: String::from("demo"),
            commit_sha: String::from(commit_sha),
            tree_hash: String::from(tree_hash),
            pr_number: None,
            reviewer_identity: String::from(IDENTITY_LOCAL_REVIEWER),
            verdict: String::from("approve"),
            issued_at: String::from("2026-12-10T19:00:00Z"),
            signer_key_id: String::from("local-ed25519"),
            scheme: String::from(SCHEME_ED25519),
            seed,
            oidc_issuer: None,
            oidc_subject: None,
            oidc_workflow_ref: None,
        });
        assert!(att.is_ok());
        let att_val = att.ok();
        let dest = review_attestation_path(&att_dir, "demo", tree_hash);
        let _ = fs::create_dir_all(att_dir.join("demo"));
        let _ = fs::write(&dest, att_val.map_or_default(|a| a.to_json()));

        let mut cfg = sample_config();
        cfg.review_attestation.required = true;
        cfg.review_attestation.attestation_dir = Some(att_dir.to_string_lossy().into_owned());

        let git_ok = || {
            MockExecutor::new(vec![
                CommandOutput {
                    exit_code: 0,
                    stdout: String::from("src/app.rs\n"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
                CommandOutput {
                    exit_code: 0,
                    stdout: format!("{commit_sha}\n"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
                CommandOutput {
                    exit_code: 0,
                    stdout: format!("{tree_hash}\n"),
                    stderr: String::new(),
                    duration_ms: 1,
                },
            ])
        };

        let ok = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions::default(),
            &git_ok(),
        );
        assert!(ok.ready, "{:?}", ok.reasons);

        let git_fail = MockExecutor::new(vec![
            CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            },
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("bad rev"),
                duration_ms: 1,
            },
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            },
        ]);
        let rev_err = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions::default(),
            &git_fail,
        );
        assert!(!rev_err.ready);

        let missing = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                attestation: Some(dir.join("missing.json")),
                ..MergeReadyOptions::default()
            },
            &git_ok(),
        );
        assert!(!missing.ready);

        let bad_json_path = dir.join("bad.json");
        let _ = fs::write(&bad_json_path, "not-json");
        let bad_json = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                attestation: Some(bad_json_path),
                ..MergeReadyOptions::default()
            },
            &git_ok(),
        );
        assert!(!bad_json.ready);

        let bad_pk = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                attestation_pubkey: Some(String::from("not-hex")),
                ..MergeReadyOptions::default()
            },
            &git_ok(),
        );
        assert!(!bad_pk.ready);

        let wrong_pk_hex =
            crate::crypto::encode_hex(&crate::crypto::ed25519_public_key(&[9u8; 32]));
        let untrusted = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                attestation_pubkey: Some(wrong_pk_hex),
                ..MergeReadyOptions::default()
            },
            &git_ok(),
        );
        assert!(!untrusted.ready);

        let _ = fs::remove_file(&pub_path);
        let mut empty_name_cfg = cfg;
        empty_name_cfg.project.name.clear();
        let no_pk = evaluate_merge_ready_with_options(
            &empty_name_cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                attestation: Some(dest),
                ..MergeReadyOptions::default()
            },
            &git_ok(),
        );
        assert!(!no_pk.ready);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::items_after_statements)]
    fn runner_parity_edge_branches_covered() {
        let dir = temp_dir("runner_parity_edges");
        let cfg = sample_config();

        // merge_bite_timings: missing dir + nested subdir + nested output parent
        let empty = merge_bite_timings(&dir.join("missing"), &dir.join("out.jsonl"));
        assert!(empty.is_ok());
        let nested_in = dir.join("timings/nested");
        let _ = fs::create_dir_all(&nested_in);
        let _ = fs::write(
            nested_in.join("s1.jsonl"),
            "{\"gate\":\"lint\",\"seconds\":1.0}\n\n{\"gate\":\"lint\",\"seconds\":1.0}\n",
        );
        let _ = fs::write(nested_in.join("ignore.txt"), "skip\n");
        let merged = merge_bite_timings(&dir.join("timings"), &dir.join("nested_out/m.jsonl"));
        assert!(merged.is_ok());

        // changed_bite_gates: code change vs gate-meta change
        struct DiffExec {
            out: String,
        }
        impl CommandExecutor for DiffExec {
            fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
                CommandOutput {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 1,
                }
            }
            fn run_program(&self, _program: &str, args: &[&str], _cwd: &Path) -> CommandOutput {
                if args.contains(&"diff") {
                    CommandOutput {
                        exit_code: 0,
                        stdout: self.out.clone(),
                        stderr: String::new(),
                        duration_ms: 1,
                    }
                } else if args.contains(&"--is-ancestor") {
                    CommandOutput {
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_ms: 1,
                    }
                } else {
                    CommandOutput {
                        exit_code: 0,
                        stdout: String::new(),
                        stderr: String::new(),
                        duration_ms: 1,
                    }
                }
            }
        }
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"bad\"\nexpect = \"replace-failed\"\n[bite.replace]\npath = \"missing.py\"\nold = \"x\"\nnew = \"y\"\n",
        );
        let loaded_for_changed = load_bites(&dir).unwrap_or_default();
        let unrelated_bites = filter_changed_bites(
            &cfg,
            loaded_for_changed.clone(),
            &dir,
            &DiffExec {
                out: String::from("src/app.py\n"),
            },
        );
        assert_eq!(unrelated_bites.len(), 0);
        let meta_bites = filter_changed_bites(
            &cfg,
            loaded_for_changed,
            &dir,
            &DiffExec {
                out: String::from("quality/bites.toml\n"),
            },
        );
        assert_eq!(meta_bites.len(), 1);

        let plant_res = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                check_plantable: true,
                ..BiteOptions::default()
            },
            &DiffExec { out: String::new() },
        );
        assert!(plant_res.is_ok_and(|r| !r.passed));

        // load_config_or_manifest from guards/manifest.toml
        let mdir = dir.join("manifest_only");
        let _ = fs::create_dir_all(mdir.join("guards"));
        let _ = fs::write(
            mdir.join("guards/manifest.toml"),
            "[[group]]\nname = \"g\"\npaths = [\"quality/**\"]\nedit = \"deny\"\n",
        );
        let loaded = load_config_or_manifest(&mdir);
        assert!(loaded.is_some_and(|c| c.guards.len() == 1));
        let empty_mdir = dir.join("manifest_empty");
        let _ = fs::create_dir_all(empty_mdir.join("guards"));
        let _ = fs::write(empty_mdir.join("guards/manifest.toml"), "# empty\n");
        assert!(load_config_or_manifest(&empty_mdir).is_some_and(|c| c.guards.is_empty()));
        let bad_mdir = dir.join("manifest_bad");
        let _ = fs::create_dir_all(bad_mdir.join("guards"));
        let _ = fs::write(bad_mdir.join("guards/manifest.toml"), "[[group\n");
        assert!(load_config_or_manifest(&bad_mdir).is_none());
        let cfg_dir = dir.join("with_ratchet_toml");
        let _ = fs::create_dir_all(&cfg_dir);
        let _ = fs::write(
            cfg_dir.join(CONFIG_FILENAME),
            "[project]\nname = \"p\"\nratchet_version = \"0.28.1\"\nschema_version = 1\nlifecycle = \"draft\"\nmerge = \"agent\"\n",
        );
        assert!(load_config_or_manifest(&cfg_dir).is_some());

        // Exercise self-bites, shard parsing/checking, timing weights, first/serial check, workflow merge-ready directly in ratchet-core
        let self_rep = super::run_self_bites();
        assert!(self_rep.passed);
        assert!(super::parse_bite_shard("bad").is_err());
        assert!(super::parse_bite_shard("x/2").is_err());
        assert!(super::parse_bite_shard("1/y").is_err());
        assert!(super::parse_bite_shard("0/2").is_err());
        assert!(super::parse_bite_shard("3/2").is_err());
        assert_eq!(super::parse_bite_shard("1/2"), Ok((1, 2)));

        let _ = fs::write(dir.join("src.py"), "x = 1\n");
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"syntax-error\"\n[bite.replace]\npath = \"src.py\"\nold = \"x = 1\"\nnew = \"x = 2\"\n[[bite]]\ngate = \"test\"\nname = \"b2\"\nexpect = \"syntax-error\"\n[bite.write]\npath = \"extra.py\"\ncontent = \"bad\"\n",
        );
        let timing_file = dir.join("bite-timing.jsonl");
        let _ = fs::write(
            &timing_file,
            "{\"gate\":\"lint\",\"bite\":\"b1\",\"seconds\":2.5}\n{\"gate\":\"bad\"}\n",
        );
        let bites_loaded = load_bites(&dir).unwrap_or_default();
        assert!(super::check_bite_shards(&bites_loaded, 2, Some(&timing_file)).0);
        assert!(!super::check_bite_shards(&bites_loaded, 0, None).0);
        let run_exec = DiffExec {
            out: String::from("src.py\n"),
        };
        let _ = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                shard: Some((1, 2)),
                timing: Some(timing_file.clone()),
                ..BiteOptions::default()
            },
            &run_exec,
        );
        let _ = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                shard: Some((1, 2)),
                timing: Some(timing_file),
                ..BiteOptions::default()
            },
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("syntax-error"),
                duration_ms: 1,
            }]),
        );
        let _ = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                changed: true,
                ..BiteOptions::default()
            },
            &run_exec,
        );
        let _ = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                pull_request_gates: true,
                check_plantable: true,
                ..BiteOptions::default()
            },
            &run_exec,
        );
        let _ = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                changed: true,
                ..BiteOptions::default()
            },
            &DiffExec { out: String::new() },
        );
        let _ = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0"), String::from("1")],
                first: vec![String::from("lint")],
                serial: vec![String::from("test")],
                ..CheckFilter::default()
            },
            &run_exec,
        );
        let first_fail = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0"), String::from("1")],
                first: vec![String::from("lint")],
                fail_fast: false,
                ..CheckFilter::default()
            },
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from("fail"),
                duration_ms: 1,
            }]),
        );
        assert!(!first_fail.passed);
        assert_eq!(first_fail.results.len(), 1);

        let wf_rep = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "origin/main",
            "HEAD",
            &MergeReadyOptions {
                target: Some(String::from("other")),
                tier1: Some(String::from("red")),
                tier2: Some(String::from("red")),
                deep: Some(String::from("green")),
                ..MergeReadyOptions::default()
            },
            &run_exec,
        );
        assert!(wf_rep.format_workflow_text().starts_with("merge: owner\n"));
        let wait_rep = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "origin/main",
            "HEAD",
            &MergeReadyOptions {
                deep: Some(String::from("wait")),
                ..MergeReadyOptions::default()
            },
            &run_exec,
        );
        assert!(wait_rep.format_workflow_text().starts_with("merge: wait\n"));
        assert!(
            wait_rep
                .format_markdown_report("abcdef123456")
                .contains("merge: wait")
        );
        let fix_rep = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "origin/main",
            "HEAD",
            &MergeReadyOptions {
                target: Some(String::from("main")),
                current: true,
                tier2: Some(String::from("red")),
                pr_tier2: Some(String::from("green")),
                fixes_tier2: true,
                deep: Some(String::from("red")),
                ..MergeReadyOptions::default()
            },
            &MockExecutor::new(vec![]),
        );
        assert!(fix_rep.format_workflow_text().starts_with("merge: agent\n"));
        assert!(
            fix_rep
                .format_markdown_report("abcdef123456")
                .contains("merge: agent")
        );
        let abs_red = dir.join("abs_red.json");
        let _ = fs::write(&abs_red, r#"{"runs":[{"state":"red"}]}"#);
        let _ = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                deep: Some(abs_red.to_string_lossy().into_owned()),
                ..MergeReadyOptions::default()
            },
            &run_exec,
        );
        let _ = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            "main",
            "HEAD",
            &MergeReadyOptions {
                deep: Some(abs_red.to_string_lossy().into_owned()),
                fixes_tier2: true,
                pr_tier2: Some(String::from("green")),
                ..MergeReadyOptions::default()
            },
            &run_exec,
        );

        // format_markdown_report with plain reason (no ': ')
        let plain_report = MergeReadyReport {
            ready: false,
            merge_policy: String::from("agent"),
            touched_guards: Vec::new(),
            gate_count: 1,
            reasons: vec![String::from("plain reason without colon")],
        };
        assert!(
            plain_report
                .format_markdown_report("abcdef123456")
                .contains("- plain reason without colon")
        );

        // check_deep_status and --current failure branches
        let _ = fs::write(dir.join("bad.json"), "{invalid");
        let _ = fs::write(dir.join("status.json"), r#"{"status":"green"}"#);
        let _ = fs::write(dir.join("no_runs.json"), r#"{"other":1}"#);
        let _ = fs::write(
            dir.join("green_runs.json"),
            r#"{"runs":[{"state":"green"}]}"#,
        );
        let _ = fs::write(
            dir.join("empty_start.json"),
            r#"{"runs":[{"state":"running"}],"start":""}"#,
        );
        let _ = fs::write(
            dir.join("with_start.json"),
            r#"{"runs":[],"start":"workflow queued"}"#,
        );
        let fail_anc = DiffExec { out: String::new() };
        for deep in [
            "red",
            "wait",
            "missing_rel.json",
            "bad.json",
            "status.json",
            "no_runs.json",
            "green_runs.json",
            "empty_start.json",
            "with_start.json",
        ] {
            let _ = evaluate_merge_ready_with_options(
                &cfg,
                &dir,
                "main",
                "HEAD",
                &MergeReadyOptions {
                    current: true,
                    deep: Some(String::from(deep)),
                    ..MergeReadyOptions::default()
                },
                &fail_anc,
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_recipes_respects_first_serial_alone_wide_fail_fast_and_report() {
        let dir = temp_dir("parallel-recipes");
        let report_path = PathBuf::from(".ratchet/timing.jsonl");

        // All green with first, serial group, alone, wide, budget, partial, report, duplicate recipe
        let ok = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::from("sh -c"),
                recipes: vec![
                    String::from("echo_a"),
                    String::from("echo_b"),
                    String::from("echo_b"),
                    String::from("echo_c"),
                    String::from("echo_alone"),
                ],
                jobs: 2,
                first: vec![String::from("echo_a")],
                serial_groups: vec![vec![String::from("echo_b"), String::from("echo_c")]],
                alone: vec![String::from("echo_alone")],
                wide: vec![String::from("echo_b"), String::from("echo_alone")],
                fail_fast: false,
                partial: true,
                budget: Some(String::from("loop")),
                report: Some(report_path.clone()),
            },
        );
        // `sh -c echo_a` exits 127 because echo_a is not a command -> exercise red output & stderr
        assert!(!ok.passed);
        assert!(ok.stdout.contains("parallel: red"));
        assert!(dir.join(&report_path).is_file());

        // Real passing recipes using `true` and `echo`
        let pass = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::from("echo"),
                recipes: vec![
                    String::from("first_ok"),
                    String::from("ser1"),
                    String::from("ser2"),
                    String::from("alone_ok"),
                ],
                jobs: 2,
                first: vec![String::from("first_ok")],
                serial_groups: vec![vec![String::from("ser1"), String::from("ser2")]],
                alone: vec![String::from("alone_ok")],
                wide: vec![String::from("ser1"), String::from("alone_ok")],
                fail_fast: true,
                partial: false,
                budget: None,
                report: Some(report_path.clone()),
            },
        );
        assert!(pass.passed);
        assert_eq!(pass.results.len(), 4);
        assert!(pass.stdout.contains("parallel: green (4 ran)"));

        // Non-newline stdout + failing alone with fail_fast + empty runner + missing binary
        let printf_pass = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::from("printf"),
                recipes: vec![String::from("hello")],
                jobs: 1,
                first: Vec::new(),
                serial_groups: Vec::new(),
                alone: Vec::new(),
                wide: Vec::new(),
                fail_fast: false,
                partial: false,
                budget: None,
                report: None,
            },
        );
        assert!(printf_pass.passed);
        assert!(printf_pass.stdout.contains("hello\n"));

        let empty_runner = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::new(),
                recipes: vec![String::new()],
                jobs: 1,
                first: Vec::new(),
                serial_groups: Vec::new(),
                alone: Vec::new(),
                wide: Vec::new(),
                fail_fast: true,
                partial: false,
                budget: None,
                report: None,
            },
        );
        assert!(!empty_runner.passed);
        assert!(empty_runner.stdout.contains("empty runner command"));

        let missing_bin = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::from("/nonexistent-ratchet-runner-bin"),
                recipes: vec![String::from("a"), String::from("b")],
                jobs: 1,
                first: Vec::new(),
                serial_groups: vec![vec![String::from("a"), String::from("b")]],
                alone: Vec::new(),
                wide: Vec::new(),
                fail_fast: true,
                partial: false,
                budget: None,
                report: None,
            },
        );
        assert!(!missing_bin.passed);
        assert_eq!(missing_bin.results.len(), 1);

        let alone_fail = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::from("false"),
                recipes: vec![String::from("a"), String::from("b")],
                jobs: 1,
                first: Vec::new(),
                serial_groups: Vec::new(),
                alone: vec![String::from("a"), String::from("b")],
                wide: Vec::new(),
                fail_fast: true,
                partial: false,
                budget: None,
                report: None,
            },
        );
        assert!(!alone_fail.passed);
        assert_eq!(alone_fail.results.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_and_bite_timings_emit_stamps_and_fault_kind() {
        let dir = temp_dir("timing-stamps");
        let report_path = PathBuf::from(".ratchet/parallel.jsonl");
        let outcome = super::run_parallel_recipes(
            &dir,
            &super::ParallelRecipeOptions {
                runner: String::from("echo"),
                recipes: vec![String::from("lint"), String::from("types")],
                jobs: 2,
                first: Vec::new(),
                serial_groups: Vec::new(),
                alone: Vec::new(),
                wide: Vec::new(),
                fail_fast: false,
                partial: false,
                budget: None,
                report: Some(report_path.clone()),
            },
        );
        assert!(outcome.passed);
        let raw = fs::read_to_string(dir.join(&report_path)).unwrap_or_default();
        let rows: Vec<crate::json::JsonValue> = raw
            .lines()
            .filter_map(|l| crate::json::parse_json(l).ok())
            .collect();
        assert_eq!(rows.len(), 3);
        for row in &rows {
            let at = row
                .get("at")
                .and_then(crate::json::JsonValue::as_str)
                .unwrap_or("");
            assert!(!at.is_empty(), "missing 'at' stamp in row: {row:?}");
            assert!(row.get("run").is_some(), "missing 'run' stamp");
            assert!(row.get("tree").is_some(), "missing 'tree' stamp");
        }
        assert!(rows.iter().any(|r| {
            r.get("kind").and_then(crate::json::JsonValue::as_str) == Some("parallel")
        }));
        let ingested_parallel =
            crate::telemetry::ingest_timing_jsonl(&dir.join(&report_path), "demo");
        assert!(ingested_parallel.iter().any(|ev| ev.ts > 0));

        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/a.txt"), "ok\n");
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"err-code\"\nwrite = { path = \"src/bad.txt\", content = \"bad\" }\n",
        );
        let bite_timing = dir.join(".ratchet/bite-timing.jsonl");
        let cfg = sample_config();
        let bite_res = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                timing: Some(bite_timing.clone()),
                ..BiteOptions::default()
            },
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 1,
                stdout: String::from("err-code"),
                stderr: String::new(),
                duration_ms: 12,
            }]),
        );
        assert!(bite_res.is_ok());
        let bite_raw = fs::read_to_string(&bite_timing).unwrap_or_default();
        let bite_rows: Vec<crate::json::JsonValue> = bite_raw
            .lines()
            .filter_map(|l| crate::json::parse_json(l).ok())
            .collect();
        assert_eq!(bite_rows.len(), 1);
        assert_eq!(
            bite_rows[0]
                .get("kind")
                .and_then(crate::json::JsonValue::as_str),
            Some("fault")
        );
        let bite_at = bite_rows[0]
            .get("at")
            .and_then(crate::json::JsonValue::as_str)
            .unwrap_or("");
        assert!(!bite_at.is_empty(), "missing 'at' stamp in bite row");
        let bite_events = crate::telemetry::ingest_timing_jsonl(&bite_timing, "demo");
        assert!(bite_events.iter().any(|ev| {
            ev.ts > 0
                && matches!(
                    &ev.payload,
                    crate::telemetry::TelemetryPayload::BiteRun { gate, bite, .. }
                        if gate == "lint" && bite == "b1"
                )
        }));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_catches_comment_noop_excludes_builtin_gates_and_flags_tautological_bites() {
        let dir = temp_dir("audit-rules");
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(
            dir.join(CONFIG_FILENAME),
            concat!(
                "[project]\nname = \"demo\"\nschema_version = 1\n\n",
                "[[gate]]\nname = \"shebang-broken\"\ntier = \"0\"\ncommand = \"#!/usr/bin/env bash && echo hi\"\n\n",
                "[[gate]]\nname = \"flags\"\ntier = \"0\"\ncommand = \"just flags\"\n\n",
                "[[gate]]\nname = \"custom-plugin\"\ntier = \"1\"\ncommand = \"ratchet gate pins --root .\"\n\n",
                "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"cargo clippy\"\n\n",
                "[[gate]]\nname = \"pins\"\ntier = \"0\"\ncommand = \"just check-pins\"\n\n",
                "[[gate]]\nname = \"test-hygiene\"\ntier = \"1\"\ncommand = \"just test-hygiene\"\n",
            ),
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\ngate = \"lint\"\nname = \"tautology-test-only\"\nexpect = \"FAIL\"\n",
                "write = { path = \"tests/fake.rs\", content = \"bad\" }\n\n",
                "[[bite]]\ngate = \"lint\"\nname = \"tautology-tools-replace\"\nexpect = \"clippy::err\"\n",
                "replace = { path = \"tools/helper.py\", old = \"a\", new = \"b\" }\n\n",
                "[[bite]]\ngate = \"lint\"\nname = \"tautology-remove\"\nexpect = \"clippy::err\"\n",
                "remove = [\"tests/x.rs\"]\n\n",
                "[[bite]]\ngate = \"lint\"\nname = \"patch-bite\"\nexpect = \"clippy::err\"\n",
                "patch = \"quality/bites/p.patch\"\n\n",
                "[[bite]]\ngate = \"test-hygiene\"\nname = \"allowed-test-domain\"\nexpect = \"skipped test\"\n",
                "write = { path = \"tests/skip.rs\", content = \"#[ignore]\" }\n",
            ),
        );
        let report = run_audit(&dir);
        assert!(!report.ok);
        assert!(report.findings.iter().any(|f| {
            f.severity == "error"
                && f.message
                    .contains("gate 'shebang-broken' command starts with '#' and runs as a bash comment no-op")
        }));
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.message.contains("gate 'flags' has no [[bite]]"))
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.message.contains("gate 'custom-plugin' has no [[bite]]"))
        );
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.message.contains("gate 'pins' has no [[bite]]"))
        );
        assert!(report.findings.iter().any(|f| {
            f.severity == "warn"
                && f.message.contains("tautology-test-only")
                && f.message.contains("tests/ or tools/")
        }));
        assert!(report.findings.iter().any(|f| {
            f.severity == "warn"
                && f.message.contains("tautology-tools-replace")
                && f.message.contains("tests/ or tools/")
        }));
        assert!(report.findings.iter().any(|f| {
            f.severity == "warn"
                && f.message.contains("tautology-remove")
                && f.message.contains("tests/ or tools/")
        }));
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.message.contains("allowed-test-domain"))
        );
        assert!(report.findings.iter().any(|f| {
            f.severity == "error"
                && f.message.contains("tautology-test-only")
                && f.message.contains("FAIL")
        }));
        let _ = fs::write(dir.join("quality/bites.toml"), "invalid = [\n");
        let bad_bites_audit = run_audit(&dir);
        assert!(!bad_bites_audit.ok);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_options_checks_pin_cache_repairs_pointer_and_prunes_safely() {
        assert_eq!(
            super::resolve_cache_dir(Some("/custom/bin"), Some("/home/u"), "bin"),
            PathBuf::from("/custom/bin")
        );
        assert_eq!(
            super::resolve_cache_dir(None, Some("/home/u"), "bin"),
            PathBuf::from("/home/u/.ratchet/bin")
        );
        assert_eq!(
            super::resolve_cache_dir(None, None, "bin"),
            PathBuf::from(".ratchet/bin")
        );

        let workspace = temp_dir("doctor-ws");
        let repo = workspace.join("repo-a");
        let sibling_a = workspace.join("repo-b");
        let extra_ws = temp_dir("doctor-extra-ws");
        let extra_repo = extra_ws.join("repo-c");
        let versions = temp_dir("doctor-versions");
        let bin_cache = temp_dir("doctor-bin-cache");
        let active_plugin = temp_dir("doctor-active-plugin");
        let _ = fs::create_dir_all(repo.join(".git"));
        let _ = fs::create_dir_all(sibling_a.join("docs/process"));
        let _ = fs::create_dir_all(&extra_repo);

        let mut cfg = sample_config();
        cfg.project.ratchet_version = String::from("0.28.1");
        let _ = fs::write(repo.join(CONFIG_FILENAME), cfg.to_toml());
        let _ = fs::write(
            sibling_a.join("docs/process/binding.md"),
            "- Ratchet plugin: 0.27.0 at 0123456789abcdef0123456789abcdef01234567\n",
        );
        let _ = fs::write(
            extra_repo.join(CONFIG_FILENAME),
            "[project]\nname = \"c\"\nschema_version = 1\nratchet_version = \"0.26.0\"\n",
        );

        let git_ok = || {
            MockExecutor::new(vec![CommandOutput {
                exit_code: 0,
                stdout: String::from("git version 2.45\n"),
                stderr: String::new(),
                duration_ms: 1,
            }])
        };

        let missing_pin = super::run_doctor_with_options(
            &repo,
            &git_ok(),
            &super::DoctorOptions {
                repair_pins: true,
                prune_pins: false,
                repair_locks: false,
                versions_dir: Some(versions.clone()),
                bin_cache_dir: Some(bin_cache.clone()),
                sibling_roots: Vec::new(),
            },
        );
        assert!(!missing_pin.ok);
        assert!(
            missing_pin
                .checks
                .iter()
                .any(|c| c.name == "pin-cache" && !c.ok)
        );
        assert!(
            missing_pin
                .checks
                .iter()
                .any(|c| c.name == "repair-pins" && !c.ok)
        );

        let _ = fs::create_dir_all(versions.join("0.28.1"));
        let _ = fs::write(
            repo.join(".git/ratchet-plugin"),
            "/nonexistent/plugin/dir\n",
        );
        let repaired = super::run_doctor_with_options(
            &repo,
            &git_ok(),
            &super::DoctorOptions {
                repair_pins: true,
                prune_pins: false,
                repair_locks: false,
                versions_dir: Some(versions.clone()),
                bin_cache_dir: Some(bin_cache.clone()),
                sibling_roots: Vec::new(),
            },
        );
        assert!(repaired.ok);
        assert!(
            repaired
                .checks
                .iter()
                .any(|c| c.name == "pin-cache" && c.ok)
        );
        assert!(
            repaired
                .checks
                .iter()
                .any(|c| c.name == "repair-pins" && c.ok && c.detail.contains("repaired"))
        );
        let written_ptr = fs::read_to_string(repo.join(".git/ratchet-plugin")).unwrap_or_default();
        assert_eq!(
            written_ptr.trim(),
            versions.join("0.28.1").to_string_lossy()
        );

        let already_valid = super::run_doctor_with_options(
            &repo,
            &git_ok(),
            &super::DoctorOptions {
                repair_pins: true,
                prune_pins: false,
                repair_locks: false,
                versions_dir: Some(versions.clone()),
                bin_cache_dir: Some(bin_cache.clone()),
                sibling_roots: Vec::new(),
            },
        );
        assert!(already_valid.ok);
        assert!(
            already_valid
                .checks
                .iter()
                .any(|c| c.name == "repair-pins" && c.detail.contains("valid"))
        );

        let non_git = temp_dir("doctor-non-git");
        let non_git_check = super::repair_plugin_pin(&non_git, &versions, &bin_cache, None);
        assert!(!non_git_check.ok);

        let _ = fs::remove_file(repo.join(".git/ratchet-plugin"));
        let _ = fs::remove_dir_all(versions.join("0.28.1"));
        let _ = fs::create_dir_all(bin_cache.join("0.28.1"));
        let bin_repaired = super::repair_plugin_pin(&repo, &versions, &bin_cache, None);
        assert!(bin_repaired.ok);
        assert!(bin_repaired.detail.contains("repaired"));

        let _ = fs::remove_file(repo.join(".git/ratchet-plugin"));
        let _ = fs::create_dir_all(repo.join(".git/ratchet-plugin"));
        let write_err = super::repair_plugin_pin(&repo, &versions, &bin_cache, None);
        assert!(!write_err.ok);
        let _ = fs::remove_dir_all(repo.join(".git/ratchet-plugin"));

        let active_target = super::find_repair_target(
            Some(crate::VERSION),
            &versions,
            &bin_cache,
            Some(&active_plugin),
        );
        assert_eq!(active_target, Some(active_plugin.clone()));

        let current_repo = workspace.join("repo-current");
        let _ = fs::create_dir_all(&current_repo);
        let _ = fs::write(
            current_repo.join(CONFIG_FILENAME),
            format!(
                "[project]\nname = \"cur\"\nschema_version = 1\nratchet_version = \"{}\"\n",
                crate::VERSION
            ),
        );
        let cur_pin = super::check_pin_cache(&current_repo, &versions, &bin_cache);
        assert!(cur_pin.ok);
        assert!(cur_pin.detail.contains("matches running ratchet"));

        let _ = fs::create_dir_all(versions.join("0.28.1"));
        let _ = fs::create_dir_all(versions.join("0.27.0"));
        let _ = fs::create_dir_all(versions.join("0.26.0"));
        let _ = fs::create_dir_all(versions.join(crate::VERSION));
        let _ = fs::create_dir_all(versions.join("0.10.0-stale"));
        let _ = fs::write(versions.join("stale-file"), "x");

        let pruned = super::run_doctor_with_options(
            &repo,
            &git_ok(),
            &super::DoctorOptions {
                repair_pins: false,
                prune_pins: true,
                repair_locks: false,
                versions_dir: Some(versions.clone()),
                bin_cache_dir: Some(bin_cache.clone()),
                sibling_roots: vec![
                    extra_repo.clone(),
                    extra_ws.clone(),
                    extra_ws.join("missing"),
                ],
            },
        );
        assert!(pruned.ok);
        let prune_check = pruned.checks.iter().find(|c| c.name == "prune-pins");
        assert!(prune_check.is_some());
        let detail = prune_check.map_or("", |c| c.detail.as_str());
        assert!(detail.contains("0.10.0-stale"), "{detail}");
        assert!(detail.contains("0.28.1"), "{detail}");
        assert!(detail.contains("0.27.0"), "{detail}");
        assert!(detail.contains("0.26.0"), "{detail}");
        assert!(detail.contains(crate::VERSION), "{detail}");
        assert!(!versions.join("0.10.0-stale").exists());
        assert!(!versions.join("stale-file").exists());
        assert!(versions.join("0.28.1").is_dir());
        assert!(versions.join("0.27.0").is_dir());
        assert!(versions.join("0.26.0").is_dir());
        assert!(versions.join(crate::VERSION).is_dir());

        let missing_vdir =
            super::prune_unreferenced_pins(&non_git, &workspace.join("no-vdir"), &[]);
        assert!(missing_vdir.ok);
        assert!(missing_vdir.detail.contains("absent"));

        let _ = fs::remove_dir_all(&workspace);
        let _ = fs::remove_dir_all(&extra_ws);
        let _ = fs::remove_dir_all(&versions);
        let _ = fs::remove_dir_all(&bin_cache);
        let _ = fs::remove_dir_all(&active_plugin);
        let _ = fs::remove_dir_all(&non_git);
    }

    #[test]
    fn status_reports_coverage_headroom_warnings_across_sources() {
        let dir = temp_dir("status-headroom");
        let cfg = sample_config();
        let _ = fs::write(dir.join(CONFIG_FILENAME), cfg.to_toml());
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join(".ratchet"));

        let _ = fs::write(dir.join("quality/thresholds.toml"), "invalid = [\n");
        assert!(run_status(&dir).is_ok_and(|s| s.warnings.is_empty()));

        let _ = fs::write(
            dir.join("quality/thresholds.toml"),
            "[ceilings.seconds]\ntier0 = 10\n",
        );
        assert!(run_status(&dir).is_ok_and(|s| s.warnings.is_empty()));

        let _ = fs::write(
            dir.join("quality/thresholds.toml"),
            concat!(
                "[python.coverage.core]\n",
                "paths = [\"src/**\"]\n",
                "line = 80.0\n",
                "branch = 75.0\n\n",
                "[python.coverage.aux]\n",
                "paths = [\"aux/**\"]\n",
                "line = 90.0\n",
            ),
        );
        let _ = fs::write(dir.join(".ratchet/coverage-actual.json"), "{}");
        assert!(run_status(&dir).is_ok_and(|s| s.warnings.is_empty()));

        let _ = fs::write(
            dir.join(".ratchet/coverage-actual.json"),
            r#"{"python.coverage.core":{"line":80.4,"branch":75.2}}"#,
        );
        assert!(run_status(&dir).is_ok_and(|s| s.warnings.is_empty()));

        let _ = fs::write(
            dir.join(".ratchet/coverage-actual.json"),
            r#"{"python.coverage.core":{"line":85.5,"branch":75.5}}"#,
        );
        let st_actual = run_status(&dir);
        assert!(st_actual.is_ok());
        let st_val = st_actual.ok();
        assert_eq!(st_val.as_ref().map(|s| s.warnings.len()), Some(2));
        assert!(
            st_val
                .as_ref()
                .is_some_and(|s| s.format_text().contains("warning: coverage headroom:"))
        );
        assert!(
            st_val
                .as_ref()
                .is_some_and(|s| s.to_json().contains("\"warnings\":["))
        );

        let _ = fs::remove_file(dir.join(".ratchet/coverage-actual.json"));
        let _ = fs::write(
            dir.join("quality/thresholds.toml"),
            "[coverage]\ncore = 80.0\ntool = \"pytest\"\n",
        );
        let _ = fs::write(
            dir.join(".ratchet/status-metrics.json"),
            r#"{"coverage":{"core":91.0}}"#,
        );
        let st_metrics = run_status(&dir);
        assert!(st_metrics.is_ok_and(|s| s.warnings.iter().any(|w| w.contains("91.0%"))));

        let _ = fs::remove_file(dir.join(".ratchet/status-metrics.json"));
        let _ = fs::write(
            dir.join(".ratchet/telemetry.jsonl"),
            "{\"kind\":\"coverage\",\"core\":88.5}\n{\"kind\":\"coverage\"}\n{\"kind\":\"gate\",\"seconds\":1.0}\n",
        );
        let st_tel = run_status(&dir);
        assert!(st_tel.is_ok_and(|s| s.warnings.iter().any(|w| w.contains("88.5%"))));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bites_forward_args_export_env_skip_sockets_link_deps_and_preserve_git_diff() {
        let dir = temp_dir("bite-prod-fixes");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("quality/bites"));
        let _ = fs::create_dir_all(dir.join(".ratchet/reports"));
        let _ = fs::create_dir_all(dir.join("target"));
        let _ = fs::create_dir_all(dir.join("node_modules/pkg"));
        let _ = fs::create_dir_all(dir.join(".venv/bin"));
        let _ = fs::write(dir.join("src/app.txt"), "clean\n");
        let _ = fs::write(
            dir.join("node_modules/pkg/index.js"),
            "module.exports = 1;\n",
        );
        let _ = fs::write(dir.join(".venv/bin/tool"), "ok\n");
        let _ = fs::write(dir.join(".ratchet/ratchetd.pid"), "12345\n");
        let _ = fs::write(dir.join(".ratchet/daemon.lock"), "locked\n");
        let _ = fs::write(dir.join(".ratchet/reports/r.lock"), "locked\n");
        let _ = fs::write(dir.join(".ratchet/keep.txt"), "keep\n");

        #[cfg(unix)]
        let (_sock_ratchet, _sock_other) = {
            let s1 =
                std::os::unix::net::UnixListener::bind(dir.join(".ratchet/ratchetd.sock")).ok();
            let s2 = std::os::unix::net::UnixListener::bind(dir.join("stray.sock")).ok();
            let _ = std::os::unix::fs::symlink("src/app.txt", dir.join("app.link"));
            (s1, s2)
        };

        let run_git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output();
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["add", "src/app.txt"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "seed"]);

        let _ = fs::write(
            dir.join("quality/bites/bad.patch"),
            "not a valid unified diff\n",
        );
        let _ = fs::write(
            dir.join("quality/bites/good.patch"),
            "diff --git a/src/app.txt b/src/app.txt\n--- a/src/app.txt\n+++ b/src/app.txt\n@@ -1 +1 @@\n-clean\n+broken\n",
        );

        let probe_script = concat!(
            "printf 'BITING=%s\\n' \"${RATCHET_BITING:-}\"; ",
            "printf 'TARGET=%s\\n' \"${CARGO_TARGET_DIR:-}\"; ",
            "printf 'ARGS=%s|%s\\n' \"${1:-}\" \"${2:-}\"; ",
            "printf 'LINK_NM=%s\\n' \"$(test -f node_modules/pkg/index.js && echo yes || echo no)\"; ",
            "printf 'LINK_VENV=%s\\n' \"$(test -f .venv/bin/tool && echo yes || echo no)\"; ",
            "printf 'NO_PID=%s\\n' \"$(test ! -e .ratchet/ratchetd.pid && echo yes || echo no)\"; ",
            "printf 'NO_LOCK=%s\\n' \"$(test ! -e .ratchet/daemon.lock && test ! -e .ratchet/reports/r.lock && echo yes || echo no)\"; ",
            "printf 'NO_SOCK=%s\\n' \"$(test ! -e .ratchet/ratchetd.sock && test ! -e stray.sock && echo yes || echo no)\"; ",
            "printf 'DIFF=%s\\n' \"$(git diff --name-only \"$(git merge-base HEAD main)\" | tr '\\n' ',')\"; ",
            "exit 1"
        );
        let mut cfg = sample_config();
        cfg.gates[0].command = format!("bash -c {}", super::posix_shell_quote(probe_script));
        cfg.gates[0].command.push_str(" _");

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"write-probe\"\n",
                "args = [\"--mode\", \"it's ok\"]\n",
                "reads = [\"src/**/*.txt\"]\n",
                "expect = [",
                "\"BITING=1\", ",
                "\"ARGS=--mode|it's ok\", ",
                "\"LINK_NM=yes\", ",
                "\"LINK_VENV=yes\", ",
                "\"NO_PID=yes\", ",
                "\"NO_LOCK=yes\", ",
                "\"NO_SOCK=yes\", ",
                "\"DIFF=src/planted.txt,\"",
                "]\n",
                "write = { path = \"src/planted.txt\", content = \"fault\\n\" }\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"patch-good\"\n",
                "expect = [\"BITING=1\", \"DIFF=src/app.txt,\"]\n",
                "patch = \"quality/bites/good.patch\"\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"patch-bad\"\n",
                "expect = [\"BITING=1\"]\n",
                "patch = \"quality/bites/bad.patch\"\n",
            ),
        );

        let loaded = load_bites(&dir);
        assert!(loaded.is_ok());
        let specs = loaded.unwrap_or_default();
        assert_eq!(specs[0].args, vec!["--mode", "it's ok"]);
        assert_eq!(specs[0].reads, vec!["src/**/*.txt"]);

        let report = run_bites(&cfg, &dir, Some("lint"), false, &SystemExecutor);
        assert!(report.is_ok());
        let rep = report.ok();
        let outcomes = rep.as_ref().map_or(&[][..], |r| r.outcomes.as_slice());
        assert_eq!(outcomes.len(), 3);
        assert!(outcomes[0].passed);
        assert!(outcomes[1].passed);
        assert!(!outcomes[2].passed);
        assert!(outcomes[2].detail.contains("git apply"));
        assert!(dir.join("node_modules/pkg/index.js").is_file());
        assert!(dir.join(".venv/bin/tool").is_file());

        let (isolated_target, persistent) =
            super::resolve_bite_cargo_target_with(&dir, &dir.join("sb"), 0, None);
        assert!(persistent);
        let cmd_with_target =
            super::build_bite_shell_command(&isolated_target, "just check", &[String::from("a'b")]);
        assert!(cmd_with_target.starts_with("export RATCHET_BITING=1; "));
        assert!(cmd_with_target.contains("CARGO_TARGET_DIR="));
        assert!(cmd_with_target.ends_with("just check 'a'\\''b'"));

        let target_out = SystemExecutor.run_shell(
            &format!(
                "unset CARGO_TARGET_DIR; {}; printf '%s' \"$CARGO_TARGET_DIR\"",
                super::build_bite_shell_command(&isolated_target, "true", &[])
            ),
            &dir,
        );
        assert_eq!(target_out.exit_code, 0);
        let target_dir = dir.join("target");
        let expected_target = fs::canonicalize(&target_dir)
            .unwrap_or(target_dir)
            .join(".ratchet-bite/slot-0")
            .to_string_lossy()
            .into_owned();
        assert_eq!(target_out.stdout, expected_target);

        let preset_out = SystemExecutor.run_shell(
            &format!(
                "export CARGO_TARGET_DIR='/custom/target'; {}; printf '%s' \"$CARGO_TARGET_DIR\"",
                super::build_bite_shell_command(&isolated_target, "true", &[])
            ),
            &dir,
        );
        assert_eq!(preset_out.exit_code, 0);
        assert_eq!(preset_out.stdout, expected_target);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bite_changed_filters_by_meta_gate_paths_reads_targets_args_and_branch_base() {
        let dir = temp_dir("bite-changed-filter");
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("crates/core/src"));
        let _ = fs::create_dir_all(dir.join("crates/api/src"));
        let _ = fs::create_dir_all(dir.join("crates/book/src"));
        let _ = fs::write(dir.join("crates/core/src/lib.rs"), "pub fn core() {}\n");
        let _ = fs::write(dir.join("crates/api/src/lib.rs"), "pub fn api() {}\n");
        let _ = fs::write(
            dir.join("crates/book/src/snapshots_tests.rs"),
            "pub fn snap() {}\n",
        );

        let cfg = RatchetConfig::parse(
            r#"
[project]
name = "demo"
schema_version = 1

[[gate]]
name = "core-lint"
tier = "0"
command = "true"
paths = ["crates/core/**"]

[[gate]]
name = "api-check"
tier = "0"
command = "true"

[[gate]]
name = "docs-check"
tier = "1"
command = "true"
"#,
        )
        .unwrap_or_default();

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"core-lint\"\n",
                "name = \"by-gate-paths\"\n",
                "write = { path = \"crates/core/src/bad.rs\", content = \"bad\" }\n\n",
                "[[bite]]\n",
                "gate = \"api-check\"\n",
                "name = \"by-reads\"\n",
                "reads = [\"crates/api/**/*.rs\"]\n",
                "write = { path = \"crates/api/src/other.rs\", content = \"bad\" }\n\n",
                "[[bite]]\n",
                "gate = \"docs-check\"\n",
                "name = \"by-target-replace\"\n",
                "replace = { path = \"docs/guide.md\", old = \"a\", new = \"b\" }\n\n",
                "[[bite]]\n",
                "gate = \"docs-check\"\n",
                "name = \"by-target-remove\"\n",
                "remove = [\"docs/old.md\"]\n\n",
                "[[bite]]\n",
                "gate = \"docs-check\"\n",
                "name = \"by-target-patch\"\n",
                "patch = \"custom/fault.patch\"\n\n",
                "[[bite]]\n",
                "gate = \"api-check\"\n",
                "name = \"by-args\"\n",
                "args = [\"--strict\", \"--file=tools/schema.json\", \"crates/cli\"]\n",
                "write = { path = \"crates/cli/src/x.rs\", content = \"x\" }\n",
            ),
        );

        let list_for = |changed: &str| -> Vec<String> {
            run_bites_with_options(
                &cfg,
                &dir,
                &BiteOptions {
                    changed: true,
                    list_only: true,
                    ..BiteOptions::default()
                },
                &MockExecutor::new(vec![CommandOutput {
                    exit_code: 0,
                    stdout: changed.to_owned(),
                    stderr: String::new(),
                    duration_ms: 1,
                }]),
            )
            .ok()
            .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect())
        };

        assert_eq!(list_for("crates/book/src/snapshots_tests.rs\n").len(), 0);
        assert_eq!(list_for("crates/core/src/lib.rs\n"), vec!["by-gate-paths"]);
        assert_eq!(list_for("crates/api/src/lib.rs\n"), vec!["by-reads"]);
        assert_eq!(list_for("docs/guide.md\n"), vec!["by-target-replace"]);
        assert_eq!(list_for("docs/old.md\n"), vec!["by-target-remove"]);
        assert_eq!(list_for("custom/fault.patch\n"), vec!["by-target-patch"]);
        assert_eq!(list_for("tools/schema.json\n"), vec!["by-args"]);
        assert_eq!(list_for("crates/cli/src/main.rs\n"), vec!["by-args"]);

        for meta in [
            "ratchet.toml\n",
            "quality/bites.toml\n",
            "quality/bites/any.patch\n",
            "docs/process/binding.md\n",
            "justfile\n",
            ".github/workflows/ci.yml\n",
        ] {
            assert_eq!(list_for(meta).len(), 6);
        }

        let run_git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output();
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "base"]);
        run_git(&["checkout", "-q", "-b", "feat/branch-only"]);
        let _ = fs::write(
            dir.join("crates/api/src/lib.rs"),
            "pub fn api() { let _ = 1; }\n",
        );
        run_git(&["add", "crates/api/src/lib.rs"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "touch api"]);

        let branch_res = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                changed: true,
                list_only: true,
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(branch_res.is_ok());
        let names: Vec<String> = branch_res
            .ok()
            .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(names, vec!["by-reads"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bite_remove_globs_stage_commit_git_history_and_node_modules_isolation() {
        let dir = temp_dir("bite-v106-sandbox");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("tests/e2e/nested"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("node_modules/pkg"));
        let _ = fs::create_dir_all(dir.join("node_modules/@scope/mod"));
        let _ = fs::create_dir_all(dir.join("venv/bin"));
        let _ = fs::write(dir.join("src/a.txt"), "v1\n");
        let _ = fs::write(dir.join("tests/e2e/a.spec.ts"), "test1\n");
        let _ = fs::write(dir.join("tests/e2e/nested/b.spec.ts"), "test2\n");
        let _ = fs::write(dir.join("node_modules/pkg/index.js"), "orig-pkg\n");
        let _ = fs::write(dir.join("node_modules/@scope/mod/index.js"), "orig-scope\n");
        let _ = fs::write(dir.join("venv/bin/py"), "ok\n");

        let run_git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output();
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["add", "src/a.txt", "tests"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "c1"]);
        let _ = fs::write(dir.join("src/a.txt"), "v2\n");
        run_git(&["add", "src/a.txt"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "c2"]);
        let _ = fs::write(dir.join("src/a.txt"), "v3\n");
        run_git(&["add", "src/a.txt"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "c3"]);

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"both\"\n",
                "stage = true\n",
                "commit = true\n",
                "write = { path = \"src/x.txt\", content = \"x\" }\n",
            ),
        );
        assert!(
            load_bites(&dir)
                .err()
                .is_some_and(|e| e.contains("cannot set both stage and commit"))
        );

        let probe_script = concat!(
            "printf 'COUNT=%s\\n' \"$(git rev-list --count HEAD)\"; ",
            "printf 'CACHED=%s\\n' \"$(git diff --cached --name-only | tr '\\n' ',')\"; ",
            "printf 'COMMITDIFF=%s\\n' \"$(git diff --name-only main..HEAD | tr '\\n' ',')\"; ",
            "printf 'SUBJ=%s\\n' \"$(git log -1 --format=%s)\"; ",
            "printf 'E2E_EMPTY=%s\\n' \"$(test -d tests/e2e && test ! -e tests/e2e/a.spec.ts && test ! -e tests/e2e/nested && test -z \"$(ls -A tests/e2e)\" && echo yes || echo no)\"; ",
            "printf 'NM_REAL=%s\\n' \"$(test -d node_modules && test ! -L node_modules && test -d node_modules/@scope && test ! -L node_modules/@scope && echo yes || echo no)\"; ",
            "printf 'NM_TRACKED=%s\\n' \"$(git ls-files node_modules venv | wc -l | tr -d ' ')\"; ",
            "printf 'VENV_OK=%s\\n' \"$(test -f venv/bin/py && echo yes || echo no)\"; ",
            "rm -f node_modules/pkg node_modules/@scope/mod; ",
            "mkdir -p node_modules/pkg node_modules/@scope/mod; ",
            "printf 'mutated\\n' > node_modules/pkg/index.js; ",
            "printf 'mutated\\n' > node_modules/@scope/mod/index.js; ",
            "exit 1"
        );
        let mut cfg = sample_config();
        cfg.gates[0].command = format!("bash -c {}", super::posix_shell_quote(probe_script));

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"glob-remove\"\n",
                "expect = [\"E2E_EMPTY=yes\", \"NM_REAL=yes\", \"NM_TRACKED=0\", \"VENV_OK=yes\"]\n",
                "remove = [\"tests/e2e/**\"]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"glob-miss\"\n",
                "expect = [\"REMOVE_MISSING\"]\n",
                "remove = [\"does/not/match/**\"]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"staged-write\"\n",
                "stage = true\n",
                "expect = [\"CACHED=src/staged.txt,\", \"NM_TRACKED=0\"]\n",
                "write = { path = \"src/staged.txt\", content = \"s\\n\" }\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"committed-write\"\n",
                "commit = true\n",
                "expect = [\"COMMITDIFF=src/committed.txt,\", \"SUBJ=test(bite): committed-write\", \"NM_TRACKED=0\"]\n",
                "write = { path = \"src/committed.txt\", content = \"c\\n\" }\n",
            ),
        );
        run_git(&["add", "quality/bites.toml"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "c4-bites"]);

        let report = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(report.is_ok());
        let rep = report.ok();
        let outcomes = rep.as_ref().map_or(&[][..], |r| r.outcomes.as_slice());
        assert_eq!(outcomes.len(), 4);
        assert!(outcomes[0].passed, "{:?}", outcomes[0]);
        assert!(!outcomes[1].passed);
        assert!(outcomes[1].detail.contains("no file matches"));
        assert!(outcomes[2].passed, "{:?}", outcomes[2]);
        assert!(outcomes[3].passed, "{:?}", outcomes[3]);

        assert_eq!(
            fs::read_to_string(dir.join("node_modules/pkg/index.js")).ok(),
            Some(String::from("orig-pkg\n"))
        );
        assert_eq!(
            fs::read_to_string(dir.join("node_modules/@scope/mod/index.js")).ok(),
            Some(String::from("orig-scope\n"))
        );

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"history-check\"\n",
                "expect = [\"COUNT=5\"]\n",
                "write = { path = \"src/h.txt\", content = \"h\\n\" }\n",
            ),
        );
        run_git(&["add", "quality/bites.toml"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "c5-clean"]);
        let hist_rep = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(hist_rep.is_ok_and(|r| r.passed));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bite_changed_excludes_tier2_and_runs_parallel_with_sequential_alone() {
        let dir = temp_dir("bite-v106-parallel");
        let marker_dir = temp_dir("bite-v106-markers");
        let _ = fs::create_dir_all(&marker_dir);
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n");

        let mdir = marker_dir.to_string_lossy().into_owned();
        let par_script = format!(
            concat!(
                "role=\"$1\"; ",
                "touch \"{mdir}/started-$role\"; ",
                "if [ \"$role\" = \"alone\" ]; then ",
                "  test -f \"{mdir}/done-p1\" && test -f \"{mdir}/done-p2\" || {{ echo 'ALONE_RAN_EARLY'; exit 0; }}; ",
                "  echo \"RAN=$role\"; exit 1; ",
                "fi; ",
                "other=\"p2\"; [ \"$role\" = \"p2\" ] && other=\"p1\"; ",
                "i=0; while [ $i -lt 200 ] && [ ! -f \"{mdir}/started-$other\" ]; do sleep 0.01; i=$((i+1)); done; ",
                "test -f \"{mdir}/started-$other\" || {{ echo 'NOT_PARALLEL'; exit 0; }}; ",
                "touch \"{mdir}/done-$role\"; ",
                "echo \"RAN=$role\"; exit 1"
            ),
            mdir = mdir
        );
        let gate_cmd = format!("bash -c {} _", super::posix_shell_quote(&par_script));

        let cfg = RatchetConfig::parse(&format!(
            r#"
[project]
name = "demo"
schema_version = 1

[[gate]]
name = "lint"
tier = "0"
command = {cmd}
paths = ["src/**"]

[[gate]]
name = "sanitizers"
tier = "2"
command = "echo SAN && exit 1"
paths = ["src/**"]
"#,
            cmd = crate::json::JsonValue::Str(gate_cmd).to_json()
        ))
        .unwrap_or_default();

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"alone-first\"\n",
                "alone = true\n",
                "args = [\"alone\"]\n",
                "expect = [\"RAN=alone\"]\n",
                "write = { path = \"src/alone.rs\", content = \"a\" }\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"par-one\"\n",
                "args = [\"p1\"]\n",
                "expect = [\"RAN=p1\"]\n",
                "write = { path = \"src/p1.rs\", content = \"1\" }\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"par-two\"\n",
                "args = [\"p2\"]\n",
                "expect = [\"RAN=p2\"]\n",
                "write = { path = \"src/p2.rs\", content = \"2\" }\n\n",
                "[[bite]]\n",
                "gate = \"sanitizers\"\n",
                "name = \"t2-san\"\n",
                "expect = [\"SANITIZER_ERR\"]\n",
                "write = { path = \"src/san.rs\", content = \"s\" }\n",
            ),
        );

        let changed_list = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                changed: true,
                list_only: true,
                ..BiteOptions::default()
            },
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 0,
                stdout: String::from("src/lib.rs\n"),
                stderr: String::new(),
                duration_ms: 1,
            }]),
        );
        let changed_names: Vec<String> = changed_list
            .ok()
            .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(changed_names, vec!["alone-first", "par-one", "par-two"]);

        let explicit_t2 = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                changed: true,
                gates: vec![String::from("sanitizers")],
                list_only: true,
                ..BiteOptions::default()
            },
            &MockExecutor::new(vec![CommandOutput {
                exit_code: 0,
                stdout: String::from("src/lib.rs\n"),
                stderr: String::new(),
                duration_ms: 1,
            }]),
        );
        let explicit_names: Vec<String> = explicit_t2
            .ok()
            .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(explicit_names, vec!["t2-san"]);

        let bare_list = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                list_only: true,
                ..BiteOptions::default()
            },
            &MockExecutor::new(vec![]),
        );
        assert_eq!(bare_list.ok().map(|r| r.outcomes.len()), Some(4));

        let par_rep = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                jobs: Some(2),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(par_rep.is_ok());
        let rep = par_rep.ok();
        assert_eq!(rep.as_ref().map(|r| r.passed), Some(true), "{rep:?}");
        let ordered_names: Vec<String> =
            rep.map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(ordered_names, vec!["alone-first", "par-one", "par-two"]);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&marker_dir);
    }

    #[test]
    fn bite_sandbox_isolates_node_modules_venv_and_preserves_remove_root() {
        let dir = temp_dir("bite-v107-isolation");
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("src/engram"));
        let _ = fs::create_dir_all(dir.join("tests/oracle/nested"));
        let _ = fs::create_dir_all(dir.join("tests/a"));
        let _ = fs::create_dir_all(dir.join("scratch/deep"));
        let _ = fs::create_dir_all(dir.join("node_modules/.bin"));
        let _ = fs::create_dir_all(dir.join("node_modules/.pnpm/vite@6.0.0"));
        let _ = fs::create_dir_all(dir.join("node_modules/.pnpm/node_modules/hoisted"));
        let _ = fs::create_dir_all(dir.join("node_modules/pkg"));
        let _ = fs::create_dir_all(dir.join(".venv/bin"));
        let _ = fs::create_dir_all(dir.join(".venv/include"));
        let _ = fs::create_dir_all(dir.join(".venv/lib/pkgconfig"));
        let _ = fs::create_dir_all(dir.join(".venv/lib/python3.12/other"));
        let _ = fs::create_dir_all(
            dir.join(".venv/lib/python3.12/site-packages/engram-0.1.0.dist-info"),
        );
        let _ = fs::create_dir_all(
            dir.join(".venv/lib/python3.12/site-packages/vendor-1.0.0.dist-info"),
        );
        let _ = fs::create_dir_all(dir.join(".venv/lib/python3.12/site-packages/vendor"));

        let _ = fs::write(dir.join("src/engram/core.py"), "x = 1\n");
        let _ = fs::write(dir.join("tests/oracle/a_test.py"), "def test_a(): pass\n");
        let _ = fs::write(
            dir.join("tests/oracle/nested/b_test.py"),
            "def test_b(): pass\n",
        );
        let _ = fs::write(dir.join("tests/a/b.py"), "def test_ab(): pass\n");
        let _ = fs::write(dir.join("scratch/deep/temp.tmp"), "tmp\n");

        let _ = fs::write(dir.join("node_modules/.bin/knip"), "#!/bin/sh\necho orig\n");
        let _ = fs::write(dir.join("node_modules/pkg/tsc.js"), "orig-tsc\n");
        let _ = fs::write(dir.join("node_modules/.modules.yaml"), "orig-modules\n");
        let _ = fs::write(
            dir.join("node_modules/.pnpm-workspace-state-v1.json"),
            "{\"orig\":true}\n",
        );
        let _ = fs::write(dir.join("node_modules/.pnpm/lock.yaml"), "orig-lock\n");
        let _ = fs::write(
            dir.join("node_modules/.pnpm/vite@6.0.0/index.js"),
            "orig-vite\n",
        );
        let _ = fs::write(
            dir.join("node_modules/.pnpm/node_modules/hoisted/index.js"),
            "orig-hoisted\n",
        );

        let venv_dir = dir.join(".venv");
        let abs_venv = fs::canonicalize(&venv_dir).unwrap_or(venv_dir);
        let abs_venv_str = abs_venv.to_string_lossy().into_owned();
        let _ = fs::write(dir.join(".venv/pyvenv.cfg"), "home = /usr/bin\n");
        let _ = fs::write(dir.join(".venv/.lock"), "");
        let _ = fs::write(dir.join(".venv/include/hdr.h"), "// hdr\n");
        let _ = fs::write(dir.join(".venv/lib/pkgconfig/a.pc"), "Name: a\n");
        let _ = fs::write(dir.join(".venv/lib/python3.12/other/note.txt"), "note\n");
        let _ = fs::write(
            dir.join(".venv/bin/pytest"),
            format!("#!{abs_venv_str}/bin/python\nimport sys\n"),
        );
        let _ = fs::write(dir.join(".venv/bin/sh-tool"), "#!/bin/sh\necho tool\n");
        let _ = fs::write(dir.join(".venv/bin/activate"), "export VIRTUAL_ENV=1\n");
        let canon_dir = fs::canonicalize(&dir).ok();
        let abs_dir_str = canon_dir
            .as_deref()
            .unwrap_or(&dir)
            .to_string_lossy()
            .into_owned();
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/_engram.pth"),
            format!("{abs_dir_str}/src\n"),
        );
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/engram.egg-link"),
            format!("{abs_dir_str}/src\n.\n"),
        );
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/plain.pth"),
            "no-repo-path\n",
        );
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/plain.txt"),
            "untouched-text\n",
        );
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/engram-0.1.0.dist-info/direct_url.json"),
            format!("{{\"url\":\"file://{abs_dir_str}\"}}\n"),
        );
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/vendor-1.0.0.dist-info/METADATA"),
            "Name: vendor\nVersion: 1.0.0\n",
        );
        let _ = fs::write(
            dir.join(".venv/lib/python3.12/site-packages/vendor/mod.py"),
            "V = 1\n",
        );

        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink("../pkg/tsc.js", dir.join("node_modules/.bin/tsc"));
            let _ = std::os::unix::fs::symlink("/usr/bin/env", dir.join(".venv/bin/python"));
            let _ = std::os::unix::fs::symlink("lib", dir.join(".venv/lib64"));

            super::rewrite_repo_paths_in_file(&dir.join("nonexistent.pth"), "/a", "/a", "/b");
            assert_eq!(
                super::rewrite_venv_shebang(b"plain text\n", "/raw", "/abs", "/dst"),
                None
            );
            assert_eq!(
                super::rewrite_venv_shebang(&[b'#', b'!', 0xff, b'\n'], "/raw", "/abs", "/dst"),
                None
            );
            assert_eq!(
                super::rewrite_venv_shebang(b"#!/bin/sh\necho ok\n", "/raw", "/abs", "/dst"),
                None
            );
            assert_eq!(
                super::rewrite_venv_shebang(
                    b"#!/abs/bin/python\nimport sys\n",
                    "/raw",
                    "/abs",
                    "/dst"
                ),
                Some(b"#!/dst/bin/python\nimport sys\n".to_vec())
            );
            assert_eq!(
                super::rewrite_venv_shebang(
                    b"#!/raw/bin/python3\nprint(1)\n",
                    "/raw",
                    "/abs",
                    "/dst"
                ),
                Some(b"#!/dst/bin/python3\nprint(1)\n".to_vec())
            );
        }

        let cmd = super::build_bite_shell_command(&dir.join("target"), "pnpm exec knip", &[]);
        assert!(cmd.contains("npm_config_verify_deps_before_run=false"));
        assert!(cmd.contains("unset SHARD SHARDS VIRTUAL_ENV RATCHET_RUN;"));

        let protected = super::protected_remove_dirs(
            &dir,
            &[
                String::from("tests/oracle/**"),
                String::from("src/engram/**"),
                String::from("tests/a/b.py"),
                String::from("root.py"),
                String::from("*.tmp"),
            ],
        );
        assert!(protected.contains(&dir.join("tests/oracle")));
        assert!(protected.contains(&dir.join("tests")));
        assert!(protected.contains(&dir.join("src/engram")));
        assert!(protected.contains(&dir.join("src")));
        assert!(protected.contains(&dir.join("tests/a")));
        assert!(!protected.contains(&dir.join("tests/a/b.py")));

        let probe_script = concat!(
            "case_name=\"$1\"; ",
            "printf 'VERIFY_DEPS=%s\\n' \"${npm_config_verify_deps_before_run:-}\"; ",
            "printf 'BIN_REAL=%s\\n' \"$(test -d node_modules/.bin && test ! -L node_modules/.bin && test -L node_modules/.bin/tsc && echo yes || echo no)\"; ",
            "printf 'PNPM_REAL=%s\\n' \"$(test -d node_modules/.pnpm && test ! -L node_modules/.pnpm && test -d node_modules/.pnpm/node_modules && test ! -L node_modules/.pnpm/node_modules && echo yes || echo no)\"; ",
            "printf 'VENV_REAL=%s\\n' \"$(test -d .venv && test ! -L .venv && test -d .venv/bin && test ! -L .venv/bin && test -L .venv/bin/python && test -L .venv/lib64 && echo yes || echo no)\"; ",
            "printf 'DISTINFO_REAL=%s\\n' \"$(test -d .venv/lib/python3.12/site-packages/vendor-1.0.0.dist-info && test ! -L .venv/lib/python3.12/site-packages/vendor-1.0.0.dist-info && test -L .venv/lib/python3.12/site-packages/vendor && echo yes || echo no)\"; ",
            "sb_abs=\"$(pwd -P)\"; ",
            "shebang=\"$(head -n 1 .venv/bin/pytest)\"; ",
            "if [ \"$shebang\" = \"#!${sb_abs}/.venv/bin/python\" ]; then echo 'SHEBANG=ok'; else echo \"SHEBANG=bad:${shebang}\"; fi; ",
            "pth=\"$(cat .venv/lib/python3.12/site-packages/_engram.pth)\"; ",
            "egg=\"$(head -n 1 .venv/lib/python3.12/site-packages/engram.egg-link)\"; ",
            "durl=\"$(cat .venv/lib/python3.12/site-packages/engram-0.1.0.dist-info/direct_url.json)\"; ",
            "if [ \"$pth\" = \"${sb_abs}/src\" ] && [ \"$egg\" = \"${sb_abs}/src\" ] && [ \"$durl\" = \"{\\\"url\\\":\\\"file://${sb_abs}\\\"}\" ]; then echo 'EDITABLE_REWRITTEN=ok'; else echo \"EDITABLE_REWRITTEN=bad\"; fi; ",
            "printf 'ENV_CLEARED=%s%s%s%s\\n' \"${SHARD:-}\" \"${SHARDS:-}\" \"${VIRTUAL_ENV:-}\" \"${RATCHET_RUN:-}\"; ",
            "printf 'mutated-knip\\n' > node_modules/.bin/knip; ",
            "printf 'mutated-modules\\n' > node_modules/.modules.yaml; ",
            "printf 'mutated-lock\\n' > node_modules/.pnpm/lock.yaml; ",
            "rm -f node_modules/.bin/tsc && printf 'replaced-tsc\\n' > node_modules/.bin/tsc; ",
            "printf 'mutated-pth\\n' > .venv/lib/python3.12/site-packages/_engram.pth; ",
            "printf '{\"url\":\"mutated\"}\\n' > .venv/lib/python3.12/site-packages/engram-0.1.0.dist-info/direct_url.json; ",
            "printf 'mutated-cfg\\n' > .venv/pyvenv.cfg; ",
            "case \"$case_name\" in ",
            "  oracle) test -d tests/oracle && test ! -e tests/oracle/a_test.py && test ! -e tests/oracle/nested && test -z \"$(ls -A tests/oracle)\" && echo 'ORACLE_EMPTY=yes' ;; ",
            "  engram) test -d src && test -d src/engram && test -z \"$(ls -A src/engram)\" && echo 'ENGRAM_EMPTY=yes' ;; ",
            "  exact) test -d tests/a && test ! -e tests/a/b.py && echo 'EXACT_KEPT_PARENT=yes' ;; ",
            "  prune) test ! -e scratch && echo 'PRUNED_TO_ROOT=yes' ;; ",
            "esac; ",
            "exit 1"
        );
        let mut cfg = sample_config();
        cfg.gates[0].command = format!("bash -c {} _", super::posix_shell_quote(probe_script));

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"remove-oracle\"\n",
                "args = [\"oracle\"]\n",
                "expect = [\"VERIFY_DEPS=false\", \"BIN_REAL=yes\", \"PNPM_REAL=yes\", \"VENV_REAL=yes\", \"DISTINFO_REAL=yes\", \"SHEBANG=ok\", \"EDITABLE_REWRITTEN=ok\", \"ENV_CLEARED=\", \"ORACLE_EMPTY=yes\"]\n",
                "remove = [\"tests/oracle/**\"]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"remove-engram\"\n",
                "args = [\"engram\"]\n",
                "expect = [\"SHEBANG=ok\", \"ENGRAM_EMPTY=yes\"]\n",
                "remove = [\"src/engram/**\"]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"remove-exact\"\n",
                "args = [\"exact\"]\n",
                "expect = [\"EXACT_KEPT_PARENT=yes\"]\n",
                "remove = [\"tests/a/b.py\"]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"remove-prune-root\"\n",
                "args = [\"prune\"]\n",
                "expect = [\"PRUNED_TO_ROOT=yes\"]\n",
                "remove = [\"**/*.tmp\"]\n",
            ),
        );

        let report = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                jobs: Some(2),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(report.is_ok());
        let rep = report.ok();
        assert_eq!(rep.as_ref().map(|r| r.passed), Some(true), "{rep:?}");

        assert_eq!(
            fs::read_to_string(dir.join("node_modules/.bin/knip")).ok(),
            Some(String::from("#!/bin/sh\necho orig\n"))
        );
        assert_eq!(
            fs::read_to_string(dir.join("node_modules/.modules.yaml")).ok(),
            Some(String::from("orig-modules\n"))
        );
        assert_eq!(
            fs::read_to_string(dir.join("node_modules/.pnpm/lock.yaml")).ok(),
            Some(String::from("orig-lock\n"))
        );
        assert!(
            fs::symlink_metadata(dir.join("node_modules/.bin/tsc"))
                .is_ok_and(|m| m.file_type().is_symlink())
        );
        assert_eq!(
            fs::read_to_string(dir.join(".venv/lib/python3.12/site-packages/_engram.pth")).ok(),
            Some(format!("{abs_dir_str}/src\n"))
        );
        assert_eq!(
            fs::read_to_string(
                dir.join(
                    ".venv/lib/python3.12/site-packages/engram-0.1.0.dist-info/direct_url.json"
                )
            )
            .ok(),
            Some(format!("{{\"url\":\"file://{abs_dir_str}\"}}\n"))
        );
        assert_eq!(
            fs::read_to_string(dir.join(".venv/pyvenv.cfg")).ok(),
            Some(String::from("home = /usr/bin\n"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_ready_real_git_enforces_verdict_guards_doors_stakes_size_disputes_and_tamper() {
        let dir = temp_dir("mr-real-git");
        let git_run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-C", &dir.to_string_lossy()])
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .status();
            assert!(status.is_ok_and(|s| s.success()), "git {args:?} failed");
        };
        let git_out = |args: &[&str]| -> String {
            std::process::Command::new("git")
                .args(["-C", &dir.to_string_lossy()])
                .args(args)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .unwrap_or_default()
        };
        let write_f = |rel: &str, body: &str| {
            let p = dir.join(rel);
            let _ = fs::create_dir_all(p.parent().unwrap_or(&dir));
            let _ = fs::write(p, body);
        };
        let write_verdict = |slug: &str, verdict: &str, extra: &str| {
            let tree = git_out(&["rev-parse", "HEAD^{tree}"]);
            write_f(
                &format!("docs/features/{slug}/verdict.json"),
                &format!(
                    "{{\"schema\":1,\"slug\":\"{slug}\",\"tree\":\"{tree}\",\"verdict\":\"{verdict}\",\"unresolved\":[],\"openQuestions\":[]{extra}}}\n"
                ),
            );
        };

        git_run(&["init", "-q", "-b", "main"]);
        let manifest = concat!(
            "[[group]]\nname = \"core\"\npaths = [\"guards/**\", \"ratchet.toml\"]\nexclude = [\"guards/allowed.txt\"]\n\n",
            "[[group]]\nname = \"contracts\"\nedit = \"append\"\npaths = [\"tests/contracts/**\"]\n\n",
            "[[door]]\nname = \"mig\"\nkind = \"change\"\npaths = [\"migrations/**\"]\nreason = \"irreversible migration\"\n\n",
            "[[door]]\nname = \"golden\"\non = \"rewrite\"\npaths = [\"golden/**\"]\nreason = \"immutable fixture\"\n\n",
            "[[door]]\nname = \"api\"\non = \"removal\"\npaths = [\"api/**\"]\nreason = \"public schema\"\n",
        );
        let binding = concat!(
            "# Binding\n\n",
            "- Life events: deployed, depended-on\n",
            "- Stakes: high-consequence\n\n",
            "## Test paths\n\n- Tests: `tests/unit/**`\n\n",
            "## Absolute paths\n\n- `src/critical/**`\n",
        );
        let thresholds = concat!(
            "[ceilings.change]\nproduct_files = 5\nproduct_lines = 10\n\n",
            "[rust.coverage.core]\npaths = [\"src/abs_cov/**\"]\nabsolute = true\nline = 100.0\n",
        );
        let ratchet_toml = concat!(
            "[project]\nname = \"demo\"\nschema_version = 1\nmerge = \"agent\"\n\n",
            "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"true\"\n",
        );
        write_f("guards/manifest.toml", manifest);
        write_f("docs/process/binding.md", binding);
        write_f("quality/thresholds.toml", thresholds);
        write_f("ratchet.toml", ratchet_toml);
        write_f("src/app.py", "a = 1\nb = 2\nc = 3\nd = 4\ne = 5\nf = 6\n");
        write_f("tests/contracts/c.py", "def test_c():\n    assert True\n");
        write_f(
            "tests/unit/u.py",
            "import os\n# comment\ndef test_u():\n    assert 1 == 1\n",
        );
        write_f("golden/g.txt", "keep\n");
        write_f("api/schema.txt", "v1\nv2\n");
        write_f(
            "docs/disputes/0001-open.md",
            "# Open\n\n- Status: open\n\nMentions src/disputed.py\n",
        );
        write_f(
            "docs/disputes/0002-closed.md",
            "# Closed\n\n- Status: upheld\n\nMentions src/app.py\n",
        );
        write_f("docs/disputes/note.txt", "not md\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "init"]);

        let cfg = load_config_or_manifest(&dir).unwrap_or_default();
        let exec = SystemExecutor;
        let eval = |head: &str| {
            evaluate_merge_ready_with_options(
                &cfg,
                &dir,
                "main",
                head,
                &MergeReadyOptions::default(),
                &exec,
            )
        };

        // Bad refs
        assert!(
            !evaluate_merge_ready_with_options(
                &cfg,
                &dir,
                "no-such-base",
                "HEAD",
                &MergeReadyOptions::default(),
                &exec
            )
            .ready
        );
        assert!(!eval("no-such-head").ready);

        // 1. Clean feature + pure append on additive guard + new door files (rewrite/removal) + pure test addition -> ready
        git_run(&["checkout", "-q", "-b", "feat/clean"]);
        write_f("src/util.py", "x = 1\n");
        write_f(
            "tests/contracts/c.py",
            "def test_c():\n    assert True\n\ndef test_c2():\n    assert 2 == 2\n",
        );
        write_f(
            "tests/unit/u.py",
            "import os\n# comment\ndef test_u():\n    assert 1 == 1\n\ndef test_u2():\n    assert 2 == 2\n",
        );
        write_f("guards/allowed.txt", "excluded\n");
        write_f("golden/new.txt", "brand new\n");
        write_f("api/new.txt", "brand new\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "feat: clean"]);
        write_verdict("clean", "approve", "");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: verdict"]);
        let r_clean = eval("HEAD");
        assert!(r_clean.ready, "{:?}", r_clean.reasons);

        // 2. Missing verdict on code change -> blocked
        git_run(&["checkout", "-q", "main"]);
        git_run(&["checkout", "-q", "-b", "feat/noverdict"]);
        write_f("src/u.py", "x = 1\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "feat: u"]);
        assert!(
            eval("HEAD")
                .reasons
                .iter()
                .any(|r| r.contains("no verdict record"))
        );

        // 3. Pure records-only with ADR -> ADR decision reason; without ADR -> ready
        git_run(&["checkout", "-q", "main"]);
        git_run(&["checkout", "-q", "-b", "feat/rec-only"]);
        write_f("GLOSSARY.md", "# Glossary\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: glossary"]);
        assert!(eval("HEAD").ready);
        write_f("docs/adr/0001-choice.md", "# Choice\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: adr"]);
        assert!(
            eval("HEAD")
                .reasons
                .iter()
                .any(|r| r.contains("records a decision"))
        );

        // 4. Bad verdict (wrong slug, stale tree, reject, non-list unresolved, openQuestions, mergeRoute=owner), multiple verdicts, invalid JSON
        git_run(&["checkout", "-q", "main"]);
        git_run(&["checkout", "-q", "-b", "feat/badv"]);
        write_f("src/u.py", "x = 1\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "feat: u"]);
        write_f(
            "docs/features/badv/verdict.json",
            "{\"slug\":\"other\",\"tree\":\"0000\",\"verdict\":\"reject\",\"unresolved\":123,\"openQuestions\":[\"q1\"],\"mergeRoute\":\"owner\",\"guardEdits\":[\"g\"]}\n",
        );
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: bad verdict"]);
        let r_badv = eval("HEAD");
        assert!(r_badv.reasons.len() >= 5, "{:?}", r_badv.reasons);
        write_f("docs/features/second/verdict.json", "{}\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: two verdicts"]);
        assert!(
            eval("HEAD")
                .reasons
                .iter()
                .any(|r| r.contains("2 verdict records"))
        );

        git_run(&["checkout", "-q", "main"]);
        git_run(&["checkout", "-q", "-b", "feat/notjson"]);
        write_f("docs/features/notjson/verdict.json", "not-json\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: notjson"]);
        assert!(
            eval("HEAD")
                .reasons
                .iter()
                .any(|r| r.contains("not a JSON object"))
        );

        // 5. Additive guard violation (deletion), immutable guard, case-folded guard, doors (change/rewrite/removal), stakes (binding + thresholds), size ceiling, open dispute (new & existing), test tamper (modified + deleted)
        git_run(&["checkout", "-q", "main"]);
        git_run(&["checkout", "-q", "-b", "feat/all-violations"]);
        write_f("tests/contracts/c.py", "def test_c():\n    pass\n");
        write_f("guards/manifest.toml", &format!("{manifest}\n# mod\n"));
        write_f("GUARDS/case.txt", "case\n");
        write_f("migrations/001.sql", "CREATE TABLE t(id INT);\n");
        write_f("golden/g.txt", "rewritten\n");
        write_f("api/schema.txt", "v1\n");
        write_f("src/critical/a.py", "1\n2\n3\n4\n5\n6\n");
        write_f("src/abs_cov/b.py", "1\n");
        write_f("src/disputed.py", "1\n");
        write_f("docs/disputes/0003-new.md", "# New\n- Status: open\n");
        write_f(
            "tests/unit/u.py",
            "import os\n# comment\ndef test_u():\n    pass\n",
        );
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "feat: violations"]);
        write_verdict("allv", "approve", "");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: verdict"]);
        let r_all = eval("HEAD");
        for needle in [
            "append-only guard path",
            "guard: guards/manifest.toml",
            "but for its case",
            "stakes:",
            "product files:",
            "product lines:",
            "door: migrations/001.sql",
            "door: golden/g.txt",
            "door: api/schema.txt",
            "adds or edits a dispute",
            "is open and names src/disputed.py",
            "test-contract-change:",
        ] {
            assert!(
                r_all.reasons.iter().any(|r| r.contains(needle)),
                "missing '{needle}' in {:?}",
                r_all.reasons
            );
        }

        // Net-negative refactor + deleted test file + non-deployed binding + manifest-less config fallback
        git_run(&["checkout", "-q", "main"]);
        git_run(&["checkout", "-q", "-b", "feat/neg-del"]);
        write_f("src/app.py", "a = 1\n");
        let _ = fs::remove_file(dir.join("tests/unit/u.py"));
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "refactor: shrink and delete test"]);
        write_verdict("negdel", "approve", "");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: verdict"]);
        let r_neg = eval("HEAD");
        assert!(!r_neg.reasons.iter().any(|r| r.starts_with("size:")));
        assert!(
            r_neg
                .reasons
                .iter()
                .any(|r| r.starts_with("test-contract-change:"))
        );

        // Disjoint orphan branch (no merge-base) + manifest-less config fallback + non-deployed binding
        git_run(&["checkout", "-q", "--orphan", "orphan-branch"]);
        git_run(&["rm", "-rf", "-q", "."]);
        write_f("o.txt", "orphan\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "orphan"]);
        assert!(
            eval("orphan-branch")
                .reasons
                .iter()
                .any(|r| r.contains("share no history"))
        );

        // Helper edge cases
        assert!(!super::mr_is_dispute_path("other.md"));
        assert!(!super::mr_is_adr_path("docs/adr/notmd"));
        assert!(super::mr_is_pure_record_path(".scratch/feat/spec.md"));
        assert!(super::mr_is_pure_record_path("docs/features/feat/spec.md"));
        assert!(!super::mr_is_assertion_line("# comment"));
        assert!(!super::mr_is_assertion_line("x = 1"));
        assert!(super::mr_is_assertion_line("expect(x)"));
        assert!(super::mr_is_assertion_line("a.toBe(1)"));
        assert!(super::mr_is_assertion_line("a.toEqual(1)"));
        assert!(super::mr_is_assertion_line("a.toThrow()"));
        assert!(super::mr_is_assertion_line("a == b"));
        assert!(super::mr_is_assertion_line("a != b"));
        let mut harness_guards = std::collections::BTreeSet::new();
        let mut harness_reasons = Vec::new();
        super::mr_guard_reasons(
            &dir,
            "main",
            "HEAD",
            &[String::from("guards/manifest.toml")],
            &super::MrManifest {
                groups: Vec::new(),
                doors: Vec::new(),
            },
            &mut harness_guards,
            &mut harness_reasons,
        );
        assert!(harness_guards.contains("harness:guards/manifest.toml"));
        let mut stakes_edge = Vec::new();
        super::mr_stakes_reasons(
            &[String::from("src/a.rs")],
            Some("- Stakes: high-consequence\n"),
            None,
            Some("bad = [\n"),
            Some("[other]\nfoo = 1\n[rust.coverage.other]\npaths = [\"x/**\"]\nabsolute = false\n"),
            &mut stakes_edge,
        );
        assert_eq!(stakes_edge, Vec::<String>::new());
        assert_eq!(
            super::mr_extract_backticks("`` `x` `unclosed"),
            vec![String::from("x")]
        );
        assert_eq!(
            super::mr_test_path_globs("# B\n\n## Test paths\n\n- Tests: none: no tests\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            super::mr_test_path_globs("# B\n\n## Test paths\n\n- other\n"),
            Vec::<String>::new()
        );
        assert!(super::mr_reviewed_tree(&dir, "no-such-ref", "x").is_none());
        let mut fallback_cfg = cfg.clone();
        fallback_cfg.guards.push(super::GuardConfig {
            name: String::from("g"),
            reason: String::new(),
            paths: vec![String::from("x/**")],
            mode: String::from("additive"),
        });
        let _ = super::load_mr_manifest(&dir, "orphan-branch", &fallback_cfg);

        // Non-deployed + no-change-ceiling branches + no-doors-active branch
        git_run(&["checkout", "-q", "main"]);
        write_f(
            "docs/process/binding.md",
            "# Binding\n\n- Life events: none\n",
        );
        write_f("quality/thresholds.toml", "[other]\nx = 1\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "chore: predeploy"]);
        let pre_sha = git_out(&["rev-parse", "HEAD"]);
        git_run(&["checkout", "-q", "-b", "feat/predeploy-child"]);
        write_f("migrations/002.sql", "SELECT 1;\n");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "feat: mig"]);
        write_verdict("prechild", "approve", "");
        git_run(&["add", "-A"]);
        git_run(&["commit", "-q", "-m", "docs: verdict"]);
        let r_pre = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            &pre_sha,
            "HEAD",
            &MergeReadyOptions::default(),
            &exec,
        );
        assert!(r_pre.ready, "{:?}", r_pre.reasons);

        // Deployed with empty ceilings.change table
        let mut r_empty = Vec::new();
        super::mr_size_reasons(
            &dir,
            &pre_sha,
            "HEAD",
            Some("- Life events: deployed\n"),
            None,
            Some("[ceilings.change]\n"),
            &mut r_empty,
        );
        assert_eq!(r_empty, Vec::<String>::new());
        super::mr_size_reasons(
            &dir,
            &pre_sha,
            "HEAD",
            Some("- Life events: deployed\n"),
            None,
            Some("[other]\nx = 1\n"),
            &mut r_empty,
        );
        assert_eq!(r_empty, Vec::<String>::new());
        super::mr_size_reasons(
            &dir,
            &pre_sha,
            "HEAD",
            Some("- Life events: deployed\n"),
            None,
            None,
            &mut r_empty,
        );
        assert_eq!(r_empty, Vec::<String>::new());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bite_setup_runs_before_fault_and_miss_reports_trimmed_output_tail() {
        let dir = temp_dir("bite-setup-tail");
        let _ = fs::create_dir_all(dir.join("src/engram"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("src/engram/core.py"), "x = 1\n");

        for bad_setup in [
            "setup = \"just install\"\n",
            "setup = [1]\n",
            "setup = [\"\"]\n",
            "setup = [\"   \"]\n",
        ] {
            let _ = fs::write(dir.join("quality/bites.toml"), bad_setup);
            assert!(super::load_bites_config(&dir).is_err());
            assert!(load_bites(&dir).is_err());
        }

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "setup = [\n",
                "  \"test -f src/engram/core.py && printf 'BITING=%s;SHARD=%s;VENV=%s\\n' \\\"${RATCHET_BITING:-}\\\" \\\"${SHARD:-}\\\" \\\"${VIRTUAL_ENV:-}\\\" > .setup_marker\"\n",
                "]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"remove-after-setup\"\n",
                "expect = [\"SETUP_SEEN=yes\", \"SRC_GONE=yes\"]\n",
                "remove = [\"src/engram/**\"]\n",
            ),
        );
        let loaded = super::load_bites_config(&dir);
        assert!(loaded.is_ok());
        assert_eq!(loaded.as_ref().map(|c| c.setup.len()), Ok(1));

        let mut cfg = sample_config();
        cfg.gates[0].command = String::from(
            "grep -q 'BITING=1;SHARD=;VENV=' .setup_marker && echo SETUP_SEEN=yes; test ! -f src/engram/core.py && echo SRC_GONE=yes; exit 1",
        );

        let plantable = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                check_plantable: true,
                ..BiteOptions::default()
            },
            &MockExecutor::new(vec![]),
        );
        assert_eq!(plantable.as_ref().map(|r| r.passed), Ok(true));

        let ran = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert_eq!(ran.as_ref().map(|r| r.passed), Ok(true), "{ran:?}");

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "setup = [\"echo boom-line >&2; exit 2\"]\n\n",
                "[[bite]]\n",
                "gate = \"lint\"\n",
                "name = \"setup-fails\"\n",
                "expect = [\"never-seen\"]\n",
                "remove = [\"src/engram/**\"]\n",
            ),
        );
        let setup_failed = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                gates: vec![String::from("lint")],
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(setup_failed.is_ok());
        let sf_rep = setup_failed.ok();
        assert_eq!(sf_rep.as_ref().map(|r| r.passed), Some(false));
        let detail = sf_rep
            .as_ref()
            .and_then(|r| r.outcomes.first())
            .map_or("", |o| o.detail.as_str());
        assert!(
            detail.contains("setup command 'echo boom-line >&2; exit 2' failed with exit code 2")
        );
        assert!(detail.contains("boom-line"));

        assert_eq!(super::format_bite_output_tail("   \n\t\n"), "");
        let six_lines = "l1\n\nl2\nl3\nl4\nl5\nl6\n";
        let tail_six = super::format_bite_output_tail(six_lines);
        assert_eq!(tail_six, " (output tail: l2 | l3 | l4 | l5 | l6)");
        let long_line = "x".repeat(300);
        let tail_long = super::format_bite_output_tail(&long_line);
        assert!(tail_long.starts_with(" (output tail: "));
        assert!(tail_long.ends_with("...)"));

        let bite = super::BiteSpec {
            gate: String::from("lint"),
            name: String::from("miss-tail"),
            expect: vec![String::from("EXPECTED_TOKEN")],
            forbid: Vec::new(),
            args: Vec::new(),
            reads: Vec::new(),
            allow_crash: false,
            stage: false,
            commit: false,
            alone: false,
            fault: BiteFault::Remove(vec![String::from("src/a")]),
        };
        let (ok_empty, msg_empty) = super::evaluate_bite_output(&bite, 1, " \n ");
        assert!(!ok_empty);
        assert_eq!(
            msg_empty,
            "output missing expected diagnostic 'EXPECTED_TOKEN'"
        );
        let (ok_tail, msg_tail) = super::evaluate_bite_output(&bite, 1, "err line 1\nerr line 2\n");
        assert!(!ok_tail);
        assert_eq!(
            msg_tail,
            "output missing expected diagnostic 'EXPECTED_TOKEN' (output tail: err line 1 | err line 2)"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bite_isolates_cargo_target_dir_and_scrubs_mutated_artifacts() {
        let dir = temp_dir("bite-cargo-iso");
        let sb = dir.join("sb");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("quality"));

        let (no_target_path, no_target_persist) =
            super::resolve_bite_cargo_target_with(&dir, &sb, 2, None);
        assert!(!no_target_persist);
        assert_eq!(no_target_path, sb.join("target/.ratchet-bite/slot-2"));

        let custom_base = dir.join("custom-target");
        let _ = fs::create_dir_all(&custom_base);
        let (env_path, env_persist) =
            super::resolve_bite_cargo_target_with(&dir, &sb, 1, Some(custom_base.as_os_str()));
        assert!(env_persist);
        let canon_custom = fs::canonicalize(&custom_base).unwrap_or(custom_base);
        assert_eq!(env_path, canon_custom.join(".ratchet-bite/slot-1"));

        let (empty_env_path, empty_env_persist) =
            super::resolve_bite_cargo_target_with(&dir, &sb, 0, Some(std::ffi::OsStr::new("")));
        assert!(!empty_env_persist);
        assert_eq!(empty_env_path, sb.join("target/.ratchet-bite/slot-0"));

        assert!(super::is_cargo_meta_path("Cargo.toml"));
        assert!(super::is_cargo_meta_path("crates/a/Cargo.toml"));
        assert!(super::is_cargo_meta_path("Cargo.lock"));
        assert!(super::is_cargo_meta_path("crates/a/build.rs"));
        assert!(super::is_cargo_meta_path(".cargo/config.toml"));
        assert!(!super::is_cargo_meta_path("src/lib.rs"));

        assert_eq!(
            super::extract_cargo_dep_hash("demo-0123456789abcdef.d"),
            Some("0123456789abcdef")
        );
        assert_eq!(super::extract_cargo_dep_hash("demo.rlib"), None);
        assert_eq!(super::extract_cargo_dep_hash("plain.d"), None);
        assert_eq!(super::extract_cargo_dep_hash("demo-short.d"), None);
        assert_eq!(
            super::extract_cargo_dep_hash("demo-zzzzzzzzzzzzzzzz.d"),
            None
        );

        let fake_target = dir.join("fake-target");
        super::scrub_cargo_target_artifacts(
            &fake_target,
            &BiteFault::Patch(String::from("p.patch")),
        );
        let dbg = fake_target.join("debug");
        let deps = dbg.join("deps");
        let fp = dbg.join(".fingerprint");
        let _ = fs::create_dir_all(&deps);
        let _ = fs::create_dir_all(fake_target.join("empty-profile"));
        let _ = fs::write(fake_target.join("CACHEDIR.TAG"), "sig\n");
        let _ = fs::create_dir_all(fp.join("demo-aaaaaaaaaaaaaaaa"));
        let _ = fs::create_dir_all(fp.join("other-bbbbbbbbbbbbbbbb"));
        let _ = fs::create_dir_all(fp.join("vendor-cccccccccccccccc"));
        let _ = fs::write(
            deps.join("demo-aaaaaaaaaaaaaaaa.d"),
            "/t/demo: src/lib.rs\n\nsrc/lib.rs:\nno_colon_line\n",
        );
        let _ = fs::write(deps.join("libdemo-aaaaaaaaaaaaaaaa.rlib"), "rlib");
        let _ = fs::write(
            deps.join("other-bbbbbbbbbbbbbbbb.d"),
            "/t/other: src/other.rs\n",
        );
        let _ = fs::write(deps.join("libother-bbbbbbbbbbbbbbbb.rlib"), "rlib");
        let _ = fs::write(
            deps.join("vendor-cccccccccccccccc.d"),
            "/t/vendor: /cargo/registry/src/vendor/lib.rs\n",
        );
        let _ = fs::write(deps.join("libvendor-cccccccccccccccc.rlib"), "rlib");
        let _ = fs::write(deps.join("ignored.txt"), "x");

        super::scrub_cargo_target_artifacts(
            &fake_target,
            &BiteFault::Write {
                path: String::from("src/unrelated.rs"),
                content: String::new(),
            },
        );
        assert!(deps.join("libdemo-aaaaaaaaaaaaaaaa.rlib").is_file());

        super::scrub_cargo_target_artifacts(
            &fake_target,
            &BiteFault::Replace(vec![(
                String::from("./src/lib.rs"),
                String::from("a"),
                String::from("b"),
            )]),
        );
        assert!(!deps.join("libdemo-aaaaaaaaaaaaaaaa.rlib").exists());
        assert!(!fp.join("demo-aaaaaaaaaaaaaaaa").exists());
        assert!(deps.join("libother-bbbbbbbbbbbbbbbb.rlib").is_file());
        assert!(deps.join("libvendor-cccccccccccccccc.rlib").is_file());

        super::scrub_cargo_target_artifacts(
            &fake_target,
            &BiteFault::Remove(vec![String::from("Cargo.toml")]),
        );
        assert!(!deps.join("libother-bbbbbbbbbbbbbbbb.rlib").exists());
        assert!(!fp.join("other-bbbbbbbbbbbbbbbb").exists());
        assert!(deps.join("libvendor-cccccccccccccccc.rlib").is_file());
        assert!(fp.join("vendor-cccccccccccccccc").is_dir());

        let _ = fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"bite_iso_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        let _ = fs::write(
            dir.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(2, 3), 5); }\n}\n",
        );
        let host_target = dir.join("target");
        let _ = fs::create_dir_all(&host_target);
        let host_target_q = super::posix_shell_quote(&host_target.to_string_lossy());
        let clean_before = SystemExecutor.run_shell(
            &format!(
                "unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS LLVM_PROFILE_FILE; CARGO_TARGET_DIR={host_target_q} cargo test --quiet"
            ),
            &dir,
        );
        assert_eq!(
            clean_before.exit_code, 0,
            "{}\n{}",
            clean_before.stdout, clean_before.stderr
        );

        let cfg = RatchetConfig::parse(concat!(
            "[project]\nname = \"bite_iso_demo\"\nschema_version = 1\n",
            "[[gate]]\nname = \"unit\"\ntier = \"1\"\ncommand = \"unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS LLVM_PROFILE_FILE; cargo test\"\n",
            "[[gate]]\nname = \"clean-probe\"\ntier = \"1\"\ncommand = \"unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS LLVM_PROFILE_FILE; cargo test && exit 1\"\n",
        ))
        .unwrap_or_default();
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\n",
                "gate = \"unit\"\n",
                "name = \"break-add\"\n",
                "expect = [\"test result: FAILED\"]\n",
                "replace = [{ path = \"src/lib.rs\", old = \"a + b\", new = \"a - b\" }]\n\n",
                "[[bite]]\n",
                "gate = \"clean-probe\"\n",
                "name = \"clean-after-scrub\"\n",
                "expect = [\"test result: ok\"]\n",
                "write = { path = \"notes.txt\", content = \"ok\\n\" }\n",
            ),
        );
        let rep = run_bites_with_options(
            &cfg,
            &dir,
            &BiteOptions {
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(rep.is_ok(), "{rep:?}");
        let outcomes = rep.map(|r| r.outcomes).unwrap_or_default();
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes[0].passed);
        assert!(outcomes[1].passed);

        let clean_after = SystemExecutor.run_shell(
            &format!(
                "unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS LLVM_PROFILE_FILE; CARGO_TARGET_DIR={host_target_q} cargo test --quiet"
            ),
            &dir,
        );
        assert_eq!(
            clean_after.exit_code, 0,
            "{}\n{}",
            clean_after.stdout, clean_after.stderr
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_detects_and_reaps_stale_locks_and_pid_files() {
        let dir = temp_dir("doctor-stale-locks");
        let _ = fs::create_dir_all(dir.join(".ratchet/reports"));
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"locks\"\nschema_version = 1\n\n[[guard]]\nname = \"g\"\npaths = [\"ratchet.toml\"]\n",
        );
        let stale_lock = dir.join(".ratchet/reports/suite-1of1.lock");
        let dead_pid = dir.join(".ratchet/ratchetd.pid");
        let live_lock = dir.join(".ratchet/reports/live-1of1.lock");
        let ignored_log = dir.join(".ratchet/reports/suite-1of1.log");
        let _ = fs::write(&stale_lock, "");
        let _ = fs::write(&dead_pid, "999999999\n");
        let _ = fs::write(&live_lock, format!("{}\n", std::process::id()));
        let _ = fs::write(&ignored_log, "ok\n");

        let git_ok_out = || CommandOutput {
            exit_code: 0,
            stdout: String::from("git version 2.45.0\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        let exec = MockExecutor::new(vec![git_ok_out()]);
        let check_only =
            super::run_doctor_with_options(&dir, &exec, &super::DoctorOptions::default());
        assert!(!check_only.ok);
        let stale_check = check_only.checks.iter().find(|c| c.name == "stale-locks");
        assert!(stale_check.is_some_and(|c| {
            !c.ok
                && c.detail.contains("ratchetd.pid")
                && c.detail.contains("reports/suite-1of1.lock")
                && !c.detail.contains("live-1of1.lock")
                && c.detail.contains("--repair-locks")
        }));
        assert!(stale_lock.is_file());
        assert!(dead_pid.is_file());

        let exec2 = MockExecutor::new(vec![git_ok_out()]);
        let repaired = super::run_doctor_with_options(
            &dir,
            &exec2,
            &super::DoctorOptions {
                repair_locks: true,
                ..super::DoctorOptions::default()
            },
        );
        assert!(repaired.ok, "{:?}", repaired.checks);
        let reaped = repaired.checks.iter().find(|c| c.name == "stale-locks");
        assert!(reaped.is_some_and(|c| c.ok && c.detail.contains("reaped")));
        assert!(!stale_lock.exists());
        assert!(!dead_pid.exists());
        assert!(live_lock.is_file());
        assert!(ignored_log.is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn structured_faults_and_bites_d_execute_end_to_end() {
        let dir = temp_dir("r3-structured-faults");
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("contracts"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(
            dir.join("contracts/openapi.v1.json"),
            "{\"info\":{\"version\":\"29.0.0-draft\"},\"paths\":{\"/a~b\":{\"get\":true}},\"items\":[10,20]}\n",
        );
        let _ = fs::write(
            dir.join("src/version.rs"),
            "pub const VERSION: &str = \"1.2.3\";\npub const CODE: u32 = 42;\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\ngate = \"api\"\nname = \"openapi-ver\"\n",
                "expect = [\"\\\"version\\\":\\\"0.0.0-bad\\\"\"]\n",
                "json_pointer = { path = \"contracts/openapi.v1.json\", pointer = \"/info/version\", value = \"0.0.0-bad\" }\n",
            ),
        );
        let _ = fs::write(
            dir.join("quality/bites.d/10-extra.toml"),
            concat!(
                "[[bite]]\ngate = \"api\"\nname = \"openapi-multi\"\n",
                "expect = [\"\\\"items\\\":[10,99]\"]\n",
                "json_pointer = [\n",
                "  { path = \"contracts/openapi.v1.json\", pointer = \"/paths/~1a~0b/get\", value = false },\n",
                "  { path = \"contracts/openapi.v1.json\", pointer = \"/items/1\", value = 99 },\n",
                "]\n\n",
                "[[bite]]\ngate = \"lint\"\nname = \"rx-swap\"\n",
                "expect = [\"CODE: u32 = 0;\"]\n",
                "regex_replace = { path = \"src/version.rs\", pattern = \"^pub\\\\s+const\\\\s+CODE:\\\\s+[a-z0-9_]+\\\\s*=\\\\s*\\\\d+;$\", replacement = \"pub const CODE: u32 = 0;\" }\n",
            ),
        );
        let _ = fs::write(dir.join("quality/bites.d/ignored.txt"), "skip\n");

        let bites_cfg = super::load_bites_config(&dir).unwrap_or_default();
        assert_eq!(bites_cfg.bites.len(), 3);
        assert_eq!(bites_cfg.bites[0].fault.kind(), "json_pointer");
        assert_eq!(bites_cfg.bites[2].fault.kind(), "regex_replace");
        assert_eq!(
            super::bite_target_paths(&bites_cfg.bites[0].fault),
            vec!["contracts/openapi.v1.json"]
        );
        assert_eq!(
            super::bite_mutated_paths(&bites_cfg.bites[0].fault),
            vec!["contracts/openapi.v1.json"]
        );
        assert_eq!(
            super::bite_mutated_paths(&bites_cfg.bites[2].fault),
            vec!["src/version.rs"]
        );
        assert_eq!(
            super::fault_scrub_scope(&bites_cfg.bites[0].fault).0,
            vec![String::from("contracts/openapi.v1.json")]
        );
        assert_eq!(
            super::fault_scrub_scope(&bites_cfg.bites[2].fault).0,
            vec![String::from("src/version.rs")]
        );

        let rcfg = RatchetConfig::parse(concat!(
            "[project]\nname = \"demo\"\nschema_version = 1\n",
            "[[gate]]\nname = \"api\"\ntier = \"0\"\ncommand = \"cat contracts/openapi.v1.json && exit 1\"\n",
            "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"cat src/version.rs && exit 1\"\n",
        ))
        .unwrap_or_default();
        let timing_out = dir.join("bite-timing.jsonl");
        let rep = run_bites_with_options(
            &rcfg,
            &dir,
            &BiteOptions {
                jobs: Some(1),
                timing: Some(timing_out.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        );
        assert!(rep.as_ref().is_ok_and(|r| r.passed), "{rep:?}");
        let timing_rows = super::read_jsonl(&timing_out);
        assert_eq!(timing_rows.len(), 3);
        assert!(timing_rows.iter().all(|r| r.get("cpu").is_some()));
        let _ = fs::remove_dir_all(&dir);
        super::prune_dead_origin_bite_slots();
    }

    #[test]
    fn json_pointer_and_mini_regex_error_and_edge_cases_covered() {
        let all_toml = super::parse_toml(
            "s = \"a\"\ni = 3\nf = 1.5\nb = true\na = [1, \"x\"]\n[t]\nk = \"v\"\n",
        )
        .unwrap_or_default();
        let converted = super::toml_to_json_value(&super::TomlValue::Table(all_toml));
        assert!(converted.to_json().contains("\"f\":1.5"));

        let mut doc = super::parse_json("{\"a\":[1]}").unwrap_or(super::JsonValue::Null);
        for bad_ptr in ["no-slash", "/missing", "/a/bad", "/a/9", "/a/0/deep"] {
            assert!(
                super::mutate_json_pointer(&mut doc, bad_ptr, super::JsonValue::Bool(true))
                    .is_err()
            );
        }
        assert!(super::mutate_json_pointer(&mut doc, "", super::JsonValue::Bool(true)).is_ok());
        assert_eq!(doc, super::JsonValue::Bool(true));

        for bad_rx in ["", "[", "[]", "[\\", "foo\\"] {
            assert!(super::compile_mini_regex(bad_rx).is_none());
        }
        assert!(super::mini_regex_replace_first("abc", "[", "x").is_err());
        assert!(super::mini_regex_replace_first("abc", "^z+$", "x").is_err());
        assert!(super::mini_regex_replace_first("abc", "^ab$", "x").is_err());
        assert!(super::mini_regex_replace_first("a\tb\nc", "\\w\\t[^0-9].+", "OK").is_err());
        assert_eq!(
            super::mini_regex_replace_first("a\tbXc\nd", "\\w\\t[^0-9].+", "OK").ok(),
            Some(String::from("OK\nd"))
        );
        assert_eq!(
            super::mini_regex_replace_first("foo-123", "[\\-a-z]+\\d*\\n?", "X").ok(),
            Some(String::from("X"))
        );
        assert_eq!(
            super::mini_regex_replace_first("end$", "end\\$$", "done").ok(),
            Some(String::from("done"))
        );

        for bad_manifest in [
            "[[bite]]\ngate = \"g\"\nname = \"b\"\nreplace = \"bad\"\n",
            "[[bite]]\ngate = \"g\"\nname = \"b\"\nreplace = [1]\n",
            "[[bite]]\ngate = \"g\"\nname = \"b\"\nregex_replace = { path = \"a\", pattern = \"\", replacement = \"x\" }\n",
            "[[bite]]\ngate = \"g\"\nname = \"b\"\njson_pointer = { path = \"a\", pointer = \"bad\", value = 1 }\n",
        ] {
            let parsed = super::parse_toml(bad_manifest).unwrap_or_default();
            let tbl = parsed
                .get("bite")
                .and_then(super::TomlValue::as_array)
                .and_then(|a| a.first())
                .and_then(super::TomlValue::as_table)
                .cloned()
                .unwrap_or_default();
            assert!(super::parse_bite_fault(&tbl).is_none(), "{bad_manifest}");
        }

        let sb_err = temp_dir("r3-apply-fault-err");
        let _ = fs::write(sb_err.join("bad.json"), "{not-json");
        assert!(
            super::apply_fault(
                &sb_err,
                &BiteFault::JsonPointer(vec![(
                    String::from("bad.json"),
                    String::from("/a"),
                    super::JsonValue::Bool(true),
                )]),
            )
            .is_err()
        );
        let _ = fs::write(sb_err.join("ok.json"), "{\"a\":1}\n");
        assert!(
            super::apply_fault(
                &sb_err,
                &BiteFault::JsonPointer(vec![(
                    String::from("ok.json"),
                    String::from("/missing/nested"),
                    super::JsonValue::Bool(true),
                )]),
            )
            .is_err()
        );
        assert!(
            super::apply_fault(
                &sb_err,
                &BiteFault::RegexReplace(vec![(
                    String::from("bad.json"),
                    String::from("^nope$"),
                    String::from("x"),
                )]),
            )
            .is_err()
        );
        let _ = fs::remove_dir_all(&sb_err);
    }

    #[test]
    fn slot_locking_pruning_and_sandbox_dep_stripping_work() {
        let dir = temp_dir("r3-slot-locks");
        let _ = fs::create_dir_all(&dir);
        assert_eq!(super::sandbox_dep_prefixes(None), Vec::<String>::new());
        assert_eq!(
            super::sandbox_dep_prefixes(Some(Path::new(""))),
            Vec::<String>::new()
        );
        assert_eq!(
            super::sandbox_dep_prefixes(Some(Path::new("/nonexistent/r3-sb"))),
            vec![String::from("/nonexistent/r3-sb")]
        );
        assert_eq!(
            super::canonicalize_or_self(Path::new("/nonexistent/r3-path")),
            PathBuf::from("/nonexistent/r3-path")
        );
        #[cfg(unix)]
        {
            let link = temp_dir("r3-slot-link");
            let _ = fs::remove_dir_all(&link);
            let _ = std::os::unix::fs::symlink(&dir, &link);
            assert_eq!(super::sandbox_dep_prefixes(Some(&link)).len(), 2);
            let _ = fs::remove_file(&link);
        }
        let prefixes = super::sandbox_dep_prefixes(Some(&dir));
        assert_ne!(prefixes.len(), 0);
        let abs_dep = format!(
            "/out/liba.rlib: /cargo/registry/v.rs {}/src/a.rs\n",
            prefixes[0]
        );
        assert!(super::dep_file_matches_sandbox_fault(
            &abs_dep,
            &prefixes,
            &[String::from("src/a.rs")],
            false,
        ));
        assert!(!super::dep_file_matches_fault(
            &abs_dep,
            &[String::from("src/a.rs")],
            false,
        ));

        let dead_origin = temp_dir("r3-dead-origin");
        let _ = fs::create_dir_all(&dead_origin);
        let lease_for_dead = super::acquire_bite_slot(&dead_origin, 7);
        let dead_slot_path = lease_for_dead.path.clone();
        let dead_lock_path = lease_for_dead.lock_path.clone();
        drop(lease_for_dead);
        let _ = dead_lock_path
            .as_ref()
            .map(|lp| fs::write(lp, "999999999\n"));
        let reacquired = super::acquire_bite_slot(&dead_origin, 7);
        assert!(!reacquired.ephemeral);
        let contended = super::acquire_bite_slot(&dead_origin, 7);
        assert!(contended.ephemeral);
        let contended_path = contended.path.clone();
        let (ephem_target, ephem_persistent) =
            super::resolve_bite_cargo_target(&dead_origin, &contended_path, 7, contended.ephemeral);
        assert!(!ephem_persistent);
        assert_eq!(ephem_target, contended_path.join("target"));
        let _ = fs::create_dir_all(&contended_path);
        drop(contended);
        assert!(!contended_path.exists());

        let fresh_empty = dir.join("fresh-empty.lock");
        let _ = fs::write(&fresh_empty, "");
        assert!(!super::is_stale_slot_lock(&fresh_empty));
        assert!(super::try_lock_slot_file(&fresh_empty).is_none());
        let _ = fs::remove_file(&fresh_empty);

        let bad_lock_parent = dir.join("not-a-dir");
        let _ = fs::write(&bad_lock_parent, "file");
        assert!(super::try_lock_slot_file(&bad_lock_parent.join("slot.lock")).is_none());

        let _ = fs::remove_dir_all(&dead_origin);
        super::prune_dead_origin_bite_slots();
        assert!(dead_slot_path.exists());
        drop(reacquired);
        super::prune_dead_origin_bite_slots();
        assert!(!dead_slot_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn test_git_ok(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .status();
        assert!(st.is_ok_and(|s| s.success()), "git {args:?} failed");
    }

    #[test]
    fn persistent_bite_slots_and_manifest_diff_selection_work() {
        let dir = temp_dir("r3-slot-and-diff");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::write(dir.join("src/a.rs"), "pub fn a() -> i32 { 1 }\n");
        let _ = fs::write(dir.join("src/b.rs"), "pub fn b() -> i32 { 2 }\n");
        test_git_ok(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"g\"\nname = \"unchanged-ok\"\nexpect = [\"SLOT_PATH=\"]\nreplace = { path = \"src/a.rs\", old = \"1\", new = \"0\" }\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.d/01.toml"),
            "[[bite]]\ngate = \"g\"\nname = \"will-edit\"\nexpect = [\"SLOT_PATH=\"]\nreplace = { path = \"src/b.rs\", old = \"2\", new = \"0\" }\n",
        );
        test_git_ok(&dir, &["add", "-A"]);
        test_git_ok(&dir, &["commit", "-q", "--no-gpg-sign", "-m", "feat: base"]);

        let log_dir = temp_dir("r3-slot-log");
        let _ = fs::create_dir_all(&log_dir);
        let slot_log = log_dir.join("slot-paths.txt");
        let slot_log_q = super::posix_shell_quote(&slot_log.to_string_lossy());
        let mut cfg = sample_config();
        cfg.gates[0].name = String::from("g");
        cfg.gates[0].command =
            format!("pwd -P >> {slot_log_q} && printf 'SLOT_PATH=%s\\n' \"$(pwd -P)\" && exit 1");
        cfg.gates.truncate(1);

        let opts_seq = BiteOptions {
            jobs: Some(1),
            ..BiteOptions::default()
        };
        assert!(
            run_bites_with_options(&cfg, &dir, &opts_seq, &SystemExecutor).is_ok_and(|r| r.passed)
        );
        let first_lines: Vec<String> = fs::read_to_string(&slot_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(first_lines.len(), 2);
        assert_eq!(first_lines[0], first_lines[1]);

        test_git_ok(&dir, &["checkout", "-q", "-b", "feat/edit-one-bite"]);
        let _ = fs::write(
            dir.join("quality/bites.d/01.toml"),
            concat!(
                "[[bite]]\ngate = \"g\"\nname = \"will-edit\"\nexpect = [\"SLOT_PATH=\"]\nreplace = { path = \"src/b.rs\", old = \"2\", new = \"99\" }\n\n",
                "[[bite]]\ngate = \"g\"\nname = \"newly-added\"\nexpect = [\"SLOT_PATH=\"]\nwrite = { path = \"src/c.rs\", content = \"bad\\n\" }\n",
            ),
        );
        test_git_ok(&dir, &["add", "quality/bites.d/01.toml"]);
        test_git_ok(
            &dir,
            &["commit", "-q", "--no-gpg-sign", "-m", "test: update 01"],
        );

        let opts_list = BiteOptions {
            changed: true,
            list_only: true,
            ..BiteOptions::default()
        };
        let listed_names: Vec<String> =
            run_bites_with_options(&cfg, &dir, &opts_list, &SystemExecutor)
                .ok()
                .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(listed_names, vec!["will-edit", "newly-added"]);

        let _ = fs::remove_file(&slot_log);
        let opts_diff = BiteOptions {
            changed: true,
            jobs: Some(1),
            ..BiteOptions::default()
        };
        let diff_run = run_bites_with_options(&cfg, &dir, &opts_diff, &SystemExecutor);
        assert!(diff_run.as_ref().is_ok_and(|r| r.passed), "{diff_run:?}");
        assert_eq!(diff_run.map_or(0, |r| r.outcomes.len()), 2);
        let after_lines: Vec<String> = fs::read_to_string(&slot_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(after_lines.len(), 2);
        assert_eq!(after_lines[0], first_lines[0]);
        assert!(after_lines[0].contains("ratchet-bite-slots/slot-0"));

        let _ = fs::write(dir.join("src/a.rs"), "pub fn a() -> i32 { 10 }\n");
        test_git_ok(&dir, &["add", "src/a.rs"]);
        test_git_ok(&dir, &["commit", "-q", "--no-gpg-sign", "-m", "feat: a"]);
        let mixed_listed: Vec<String> =
            run_bites_with_options(&cfg, &dir, &opts_list, &SystemExecutor)
                .ok()
                .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(
            mixed_listed,
            vec!["unchanged-ok", "will-edit", "newly-added"]
        );

        let _ = fs::remove_file(&slot_log);
        let opts_limited = BiteOptions {
            gates: vec![String::from("g")],
            jobs: Some(1),
            limit: Some(1),
            ..BiteOptions::default()
        };
        let limited_run = run_bites_with_options(&cfg, &dir, &opts_limited, &SystemExecutor);
        assert!(
            limited_run.as_ref().is_ok_and(|r| r.passed),
            "{limited_run:?}"
        );
        assert_eq!(limited_run.map_or(0, |r| r.outcomes.len()), 1);
        let limited_lines: Vec<String> = fs::read_to_string(&slot_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(limited_lines.len(), 1);

        test_git_ok(&dir, &["checkout", "-q", "main"]);
        test_git_ok(&dir, &["checkout", "-q", "-b", "feat/edit-setup-only"]);
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "setup = [\"echo setup-changed\"]\n\n",
                "[[bite]]\ngate = \"g\"\nname = \"unchanged-ok\"\nexpect = [\"SLOT_PATH=\"]\nreplace = { path = \"src/a.rs\", old = \"1\", new = \"0\" }\n",
            ),
        );
        test_git_ok(&dir, &["add", "quality/bites.toml"]);
        test_git_ok(
            &dir,
            &["commit", "-q", "--no-gpg-sign", "-m", "chore: edit setup"],
        );
        let setup_changed_listed: Vec<String> =
            run_bites_with_options(&cfg, &dir, &opts_list, &SystemExecutor)
                .ok()
                .map_or_default(|r| r.outcomes.into_iter().map(|o| o.name).collect());
        assert_eq!(setup_changed_listed, vec!["unchanged-ok", "will-edit"]);

        let _ = fs::remove_dir_all(dir.join(".git"));
        let nongit_prep = super::acquire_bite_slot(&dir, 0);
        assert!(super::prepare_bite_sandbox(&dir, &nongit_prep.path, "nongit").is_ok());
        assert!(!nongit_prep.path.join(".git").exists());
        drop(nongit_prep);
        let _ = fs::remove_dir_all(&log_dir);
        let _ = fs::remove_dir_all(&dir);
        super::prune_dead_origin_bite_slots();
    }

    #[test]
    fn expect_hygiene_rejects_generic_empty_and_short_phrases_by_default() {
        let dir = temp_dir("r3-hygiene");
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n");
        let _ = fs::write(
            dir.join(CONFIG_FILENAME),
            concat!(
                "[project]\nname = \"hygiene\"\nschema_version = 1\nmerge = \"agent\"\n\n",
                "[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"echo concrete diagnostic message FAIL && exit 1\"\n",
            ),
        );
        let cfg = load_config_or_manifest(&dir).unwrap_or_default();

        for bad_expect_toml in [
            "[[bite]]\ngate = \"lint\"\nname = \"no-exp\"\nwrite = { path = \"src/x.rs\", content = \"x\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"empty-exp\"\nexpect = \"\"\nwrite = { path = \"src/x.rs\", content = \"x\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"fail-exp\"\nexpect = \"FAIL\"\nwrite = { path = \"src/x.rs\", content = \"x\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"error-exp\"\nexpect = \"ERROR\"\nwrite = { path = \"src/x.rs\", content = \"x\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"exit1-exp\"\nexpect = \"Exit Code 1\"\nwrite = { path = \"src/x.rs\", content = \"x\" }\n",
            "[[bite]]\ngate = \"lint\"\nname = \"short-exp\"\nexpect = \"err12\"\nwrite = { path = \"src/x.rs\", content = \"x\" }\n",
        ] {
            let _ = fs::write(dir.join("quality/bites.toml"), bad_expect_toml);
            assert!(!run_audit(&dir).ok, "{bad_expect_toml}");
            let bite_rep = run_bites_with_options(
                &cfg,
                &dir,
                &BiteOptions {
                    jobs: Some(1),
                    ..BiteOptions::default()
                },
                &SystemExecutor,
            );
            assert!(bite_rep.is_ok_and(|r| !r.passed));
        }

        let _ = fs::write(
            dir.join("quality/bites.toml"),
            concat!(
                "[[bite]]\ngate = \"lint\"\nname = \"concrete-ok\"\nexpect = \"concrete diagnostic\"\n",
                "write = { path = \"src/x.rs\", content = \"x\" }\n\n",
                "[[bite]]\ngate = \"lint\"\nname = \"scaffold-ok\"\nexpect = \"FAIL\"\n",
                "write = { path = \"quality/bites/_ratchet_bite_lint\", content = \"x\" }\n",
            ),
        );
        assert!(run_audit(&dir).ok);
        assert!(
            run_bites_with_options(
                &cfg,
                &dir,
                &BiteOptions {
                    jobs: Some(1),
                    ..BiteOptions::default()
                },
                &SystemExecutor,
            )
            .is_ok_and(|r| r.passed)
        );
        let _ = fs::remove_dir_all(&dir);
        super::prune_dead_origin_bite_slots();
    }

    #[test]
    fn stacked_non_default_base_blocks_auto_merge_ready() {
        let dir = temp_dir("r3-stacked-base");
        let _ = fs::create_dir_all(&dir);
        let cfg = sample_config();
        let run_git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output();
        };
        let _ = fs::write(dir.join("README.md"), "# Demo\n");
        run_git(&["init", "-q", "-b", "develop"]);
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "feat: init"]);
        let default_sha = super::mr_git(&dir, &["rev-parse", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_owned();
        run_git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        run_git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/develop",
        ]);
        run_git(&["checkout", "-q", "-b", "feat/stacked-parent"]);
        let _ = fs::write(dir.join("README.md"), "# Demo stacked\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "feat: parent"]);
        let stacked_sha = super::mr_git(&dir, &["rev-parse", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_owned();

        assert!(super::is_default_base_ref(&dir, "develop"));
        assert!(super::is_default_base_ref(&dir, "origin/main"));
        assert!(super::is_default_base_ref(&dir, "refs/heads/master"));
        assert!(!super::is_default_base_ref(&dir, "feat/stacked-parent"));
        assert!(super::is_hex_base_on_default_branch(&dir, &default_sha));
        assert!(!super::is_hex_base_on_default_branch(&dir, &stacked_sha));

        let no_default = temp_dir("r3-no-default-branch");
        let _ = fs::create_dir_all(&no_default);
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&no_default)
            .args(["init", "-q", "-b", "custom-only"])
            .output();
        assert!(!super::is_hex_base_on_default_branch(
            &no_default,
            &default_sha
        ));
        let _ = fs::remove_dir_all(&no_default);

        let dir_str = dir.to_string_lossy().into_owned();
        let other_ws = temp_dir("r3-other-workspace");
        let _ = fs::create_dir_all(&other_ws);
        let other_ws_str = other_ws.to_string_lossy().into_owned();
        assert!(super::github_env_applies_to_root(&dir, None));
        assert!(super::github_env_applies_to_root(&dir, Some("")));
        assert!(super::github_env_applies_to_root(&dir, Some(&dir_str)));
        assert!(!super::github_env_applies_to_root(
            &dir,
            Some(&other_ws_str)
        ));
        let missing_a = dir.join("missing-root-a");
        let missing_b = other_ws.join("missing-ws-b");
        assert!(!super::github_env_applies_to_root(
            &missing_a,
            Some(&missing_b.to_string_lossy()),
        ));

        let mut reasons = Vec::new();
        super::check_non_default_base_reasons(
            &dir,
            "feat/stacked-parent",
            Some("feat/stacked-parent"),
            super::GitHubBaseEnv {
                event: Some("pull_request"),
                base_ref: Some("feat/stacked-parent"),
                workspace: Some(&dir_str),
            },
            &mut reasons,
        );
        assert_eq!(reasons.len(), 3);
        assert!(reasons.iter().all(|r| r.starts_with("non-default-base:")));

        let mut pr_target_reasons = Vec::new();
        super::check_non_default_base_reasons(
            &dir,
            &stacked_sha,
            None,
            super::GitHubBaseEnv {
                event: Some("pull_request_target"),
                base_ref: Some("feat/stacked-parent"),
                workspace: None,
            },
            &mut pr_target_reasons,
        );
        assert_eq!(pr_target_reasons.len(), 2);
        assert!(
            pr_target_reasons
                .iter()
                .all(|r| r.starts_with("non-default-base:"))
        );

        let mut default_sha_reasons = Vec::new();
        super::check_non_default_base_reasons(
            &dir,
            "",
            None,
            super::GitHubBaseEnv {
                event: None,
                base_ref: None,
                workspace: None,
            },
            &mut default_sha_reasons,
        );
        super::check_non_default_base_reasons(
            &dir,
            &default_sha,
            None,
            super::GitHubBaseEnv {
                event: Some("pull_request_target"),
                base_ref: Some("develop"),
                workspace: Some(&dir_str),
            },
            &mut default_sha_reasons,
        );
        super::check_non_default_base_reasons(
            &dir,
            &default_sha,
            None,
            super::GitHubBaseEnv {
                event: Some("pull_request"),
                base_ref: Some("feat/stacked-parent"),
                workspace: Some(&other_ws_str),
            },
            &mut default_sha_reasons,
        );
        assert_eq!(default_sha_reasons, Vec::<String>::new());
        let _ = fs::remove_dir_all(&other_ws);

        let stacked_mr = evaluate_merge_ready_with_options(
            &cfg,
            &dir,
            &stacked_sha,
            "HEAD",
            &MergeReadyOptions::default(),
            &MockExecutor::new(vec![]),
        );
        assert!(!stacked_mr.ready);
        assert_eq!(stacked_mr.verdict_line(), "merge: owner");
        assert!(
            stacked_mr
                .reasons
                .iter()
                .any(|r| r.starts_with("non-default-base:"))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_git_error_symlink_prefix_and_invalid_base_manifest_fallbacks_work() {
        let dir = temp_dir("r3-fallbacks");
        let _ = fs::create_dir_all(dir.join("real"));
        #[cfg(unix)]
        {
            let link = dir.join("sym");
            let _ = std::os::unix::fs::symlink(dir.join("real"), &link);
            assert_eq!(super::sandbox_dep_prefixes(Some(&link)).len(), 2);
        }
        let sb_dotgit = dir.join("sb-with-git");
        let _ = fs::create_dir_all(sb_dotgit.join(".git"));
        assert!(super::prepare_bite_sandbox(&dir.join("real"), &sb_dotgit, "s").is_ok());
        assert!(!sb_dotgit.join(".git").exists());

        let git_repo = dir.join("repo");
        let _ = fs::create_dir_all(git_repo.join("quality/bites.d"));
        let run_git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&git_repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output();
        };
        run_git(&["init", "-q", "-b", "main"]);
        let _ = fs::write(git_repo.join("quality/bites.toml"), "invalid = [\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "chore: bad main"]);
        assert!(
            super::ensure_slot_git_base(
                &git_repo,
                &git_repo.join(".git"),
                &dir.join("bad-slot"),
                "deadbeef",
                "s",
            )
            .is_err()
        );
        assert!(super::load_base_bites_from_git(&git_repo).is_none());

        let _ = fs::remove_file(git_repo.join("quality/bites.toml"));
        let _ = fs::write(git_repo.join("quality/bites.d/01.toml"), "bad = [\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "chore: bad frag"]);
        let _ = fs::write(git_repo.join("quality/bites.d/02.toml"), "still_bad = [\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "--no-gpg-sign", "-m", "chore: bad frag 2"]);
        assert!(super::load_base_bites_from_git(&git_repo).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
