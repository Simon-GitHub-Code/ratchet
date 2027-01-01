use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use crate::ci_ops::append_jsonl;
use crate::config::{GateConfig, RatchetConfig};
use crate::json::JsonValue;
use crate::telemetry::{emit_gate_run_telemetry, measure_child_cpu, read_children_cpu_seconds};

mod bite;
mod bite_sandbox;
mod merge;
mod ops;

pub use bite::{
    BiteFault, BiteOptions, BiteOutcome, BiteReport, BiteSpec, BitesConfig, check_bite_shards,
    list_bites_files, load_bites, load_bites_config, merge_bite_timings, parse_bite_shard,
    run_bites, run_bites_with_options, run_self_bites,
};
pub use merge::{
    MergeReadyOptions, MergeReadyReport, evaluate_merge_ready, evaluate_merge_ready_with_options,
    load_config_or_manifest,
};
pub use ops::{
    AuditFinding, AuditReport, DisputeRecord, DoctorCheck, DoctorOptions, DoctorReport,
    NextRecommendation, StatusReport, WatchCiReport, create_dispute, list_disputes, recommend_next,
    run_audit, run_doctor, run_doctor_with_options, run_status, run_watch_ci,
};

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
    pub blocked_by: Option<String>,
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
                let mut fields = vec![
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
                ];
                if let Some(ref upstream) = r.blocked_by {
                    fields.push((String::from("blocked_by"), JsonValue::Str(upstream.clone())));
                }
                JsonValue::Object(fields)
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
        self.format_text_with_verbose(false)
    }

    #[must_use]
    pub fn format_text_with_verbose(&self, verbose: bool) -> String {
        let mut out = String::new();
        for res in &self.results {
            if let Some(ref upstream) = res.blocked_by {
                let _ = writeln!(
                    out,
                    "[BLOCKED] tier {} {} (blocked_by: {upstream})",
                    res.tier, res.name
                );
                continue;
            }
            let status = if res.passed { "PASS" } else { "FAIL" };
            let _ = writeln!(
                out,
                "[{status}] tier {} {} ({}ms)",
                res.tier, res.name, res.duration_ms
            );
            if !res.passed {
                let card = crate::failure_card::extract_failure_card(
                    &res.name,
                    &res.command,
                    &res.stdout,
                    &res.stderr,
                );
                out.push_str(&card.format_5_lines());
                if verbose && !res.stderr.trim().is_empty() {
                    let _ = writeln!(out, "  stderr: {}", res.stderr.trim());
                }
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
    let serial_set: BTreeSet<&str> = filter.serial.iter().map(String::as_str).collect();
    let schedule: Vec<crate::daemon::ScheduledSlot> = selected
        .iter()
        .enumerate()
        .map(|(idx, gate)| {
            crate::daemon::schedule_slot(
                idx,
                gate,
                first_set.contains(gate.name.as_str()),
                serial_set.contains(gate.name.as_str()),
            )
        })
        .collect();
    let deps = crate::daemon::resolve_gate_dependencies(&selected);
    let gate_names: Vec<String> = selected.iter().map(|g| g.name.clone()).collect();
    let mut outputs: BTreeMap<usize, CommandOutput> = BTreeMap::new();
    let mut blocked: BTreeMap<usize, String> = BTreeMap::new();
    if executor.supports_parallel() && selected.len() > 1 {
        let workers = std::thread::available_parallelism()
            .map_or(2, |n| n.get().min(4))
            .max(1);
        let out_lock = std::sync::Mutex::new(BTreeMap::new());
        let outcomes = crate::daemon::run_phased_dag_with_deps(
            &schedule,
            &deps,
            &gate_names,
            workers,
            filter.fail_fast,
            &|idx| {
                let out = SystemExecutor.run_shell(&selected[idx].command, root);
                let passed = out.exit_code == 0;
                let mut guard = out_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.insert(idx, out);
                passed
            },
        );
        outputs = out_lock
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (idx, _passed, reason) in outcomes {
            blocked.extend(reason.map(|u| (idx, u)));
        }
    } else {
        let mut ordered_slots: Vec<(usize, crate::daemon::ScheduledSlot)> = schedule
            .into_iter()
            .map(|s| {
                let serial_pos = filter
                    .serial
                    .iter()
                    .position(|n| n == &selected[s.idx].name)
                    .unwrap_or(usize::MAX);
                (serial_pos, s)
            })
            .collect();
        ordered_slots.sort_by_key(|(serial_pos, s)| (s.phase, *serial_pos, s.idx));
        let serial_schedule: Vec<crate::daemon::ScheduledSlot> =
            ordered_slots.into_iter().map(|(_, s)| s).collect();
        let outcomes = crate::daemon::run_phased_dag_serial_with_deps(
            &serial_schedule,
            &deps,
            &gate_names,
            filter.fail_fast,
            &mut |idx| {
                let out = executor.run_shell(&selected[idx].command, root);
                let passed = out.exit_code == 0;
                outputs.insert(idx, out);
                passed
            },
        );
        for (idx, _passed, reason) in outcomes {
            blocked.extend(reason.map(|u| (idx, u)));
        }
    }

    let mut results = Vec::new();
    let mut ceiling_warnings = Vec::new();
    let mut tier_totals: BTreeMap<&str, u64> = BTreeMap::new();
    let mut total_ms = 0u64;
    let mut all_passed = true;

    for (idx, gate) in selected.iter().enumerate() {
        if let Some(upstream) = blocked.remove(&idx) {
            all_passed = false;
            results.push(GateRunResult {
                name: gate.name.clone(),
                tier: gate.tier.clone(),
                command: gate.command.clone(),
                passed: false,
                exit_code: 0,
                duration_ms: 0,
                over_ceiling: false,
                blocked_by: Some(upstream),
                stdout: String::new(),
                stderr: String::new(),
            });
            continue;
        }
        let Some(out) = outputs.remove(&idx) else {
            continue;
        };
        let passed = out.exit_code == 0;
        if !passed {
            all_passed = false;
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
            blocked_by: None,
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

    let shadow_mode = config.opt_ins.get(crate::shadow::SHADOW_MODE_OPT_IN) == Some(&true);
    let report_passed = if shadow_mode && !all_passed {
        let failed_count = results
            .iter()
            .filter(|r| !r.passed && r.blocked_by.is_none())
            .count();
        ceiling_warnings.push(format!(
            "shadow_mode: {failed_count} failing gate(s) downgraded to warnings"
        ));
        true
    } else {
        all_passed
    };

    CheckReport {
        passed: report_passed,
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
                blocked_by: None,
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
                blocked_by: None,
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
            blocked_by: None,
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

#[cfg(test)]
use crate::ci_ops::read_jsonl;
#[cfg(test)]
use crate::config::GuardConfig;
#[cfg(test)]
use crate::json::parse_json;
#[cfg(test)]
use crate::toml::{TomlValue, parse_toml};
#[cfg(test)]
use bite::{
    bite_target_paths, build_bite_shell_command, compile_mini_regex, dep_file_matches_fault,
    dep_file_matches_sandbox_fault, evaluate_bite_output, extract_cargo_dep_hash,
    fault_scrub_scope, filter_changed_bites, format_bite_output_tail, is_cargo_meta_path,
    load_base_bites_from_git, mini_regex_replace_first, parse_bite_fault, posix_shell_quote,
    resolve_bite_cargo_target, resolve_bite_cargo_target_with, sandbox_dep_prefixes,
    scrub_cargo_target_artifacts, toml_to_json_value,
};
#[cfg(test)]
use bite_sandbox::{
    acquire_bite_slot, apply_fault, canonicalize_or_self, ensure_slot_git_base, is_stale_slot_lock,
    mutate_json_pointer, prepare_bite_sandbox, protected_remove_dirs, prune_dead_origin_bite_slots,
    rewrite_repo_paths_in_file, rewrite_venv_shebang, try_lock_slot_file,
};
#[cfg(test)]
use merge::{
    GitHubBaseEnv, MrManifest, check_non_default_base_reasons, github_env_applies_to_root,
    is_default_base_ref, is_hex_base_on_default_branch, load_mr_manifest, mr_extract_backticks,
    mr_git, mr_guard_reasons, mr_is_adr_path, mr_is_assertion_line, mr_is_dispute_path,
    mr_is_pure_record_path, mr_reviewed_tree, mr_size_reasons, mr_stakes_reasons,
    mr_test_path_globs,
};
#[cfg(test)]
use ops::{
    bite_mutated_paths, check_pin_cache, find_repair_target, prune_unreferenced_pins,
    repair_plugin_pin, resolve_cache_dir,
};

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
        struct MapExec {
            outs: std::collections::BTreeMap<&'static str, CommandOutput>,
        }
        impl CommandExecutor for MapExec {
            fn run_shell(&self, command: &str, _cwd: &Path) -> CommandOutput {
                self.outs.get(command).cloned().unwrap_or(CommandOutput {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 1,
                })
            }
            fn run_program(&self, _p: &str, _a: &[&str], cwd: &Path) -> CommandOutput {
                self.run_shell("", cwd)
            }
        }
        let dir = temp_dir("sysexec");
        let exec = SystemExecutor;
        let ok = exec.run_shell("echo hello", &dir);
        assert_eq!(ok.exit_code, 0);
        assert_eq!(ok.stdout.trim(), "hello");

        let missing = exec.run_program("nonexistent-ratchet-binary-xyz", &[], &dir);
        assert_eq!(missing.exit_code, 127);
        assert_ne!(missing.stderr, "");

        let dep_cfg = RatchetConfig::parse(
            "[project]\nname = \"dep\"\nschema_version = 1\n[[gate]]\nname = \"clippy\"\ntier = \"0\"\ncommand = \"cargo clippy > .ratchet/tier0-rust.ok\"\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"cat .ratchet/tier0-rust.ok\"\n[[gate]]\nname = \"types\"\ntier = \"0\"\ncommand = \"cat .ratchet/tier0-rust.ok\"\n[[gate]]\nname = \"deadcode\"\ntier = \"0\"\ncommand = \"echo dead\"\ndepends_on = [\"lint\"]\n",
        );
        let _ = (MapExec {
            outs: std::collections::BTreeMap::new(),
        })
        .run_program("", &[], &dir);
        assert!(dep_cfg.is_ok());
        let cfg = dep_cfg.unwrap_or_default();
        let mut fail_outputs = std::collections::BTreeMap::new();
        fail_outputs.insert(
            "cargo clippy > .ratchet/tier0-rust.ok",
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::from(
                    "error[E0308]: mismatched types\n  --> crates/a/src/lib.rs:42:5\n",
                ),
                duration_ms: 5,
            },
        );
        let rep = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0")],
                ..CheckFilter::default()
            },
            &MapExec { outs: fail_outputs },
        );
        assert!(!rep.passed);
        assert_eq!(
            rep.results
                .iter()
                .filter(|r| r.blocked_by.as_deref() == Some("clippy"))
                .count(),
            3
        );
        let compact = rep.format_text();
        assert!(compact.contains("  gate: clippy"));
        assert!(compact.contains("[BLOCKED] tier 0 lint (blocked_by: clippy)"));
        assert!(!compact.contains("  stderr:"));
        assert!(rep.format_text_with_verbose(true).contains("  stderr:"));
        assert!(rep.to_json().contains("\"blocked_by\":\"clippy\""));

        let par_dep_cfg = RatchetConfig::parse(
            "[project]\nname = \"pdep\"\nschema_version = 1\n[[gate]]\nname = \"clippy\"\ntier = \"0\"\ncommand = \"false\"\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"true\"\ndepends_on = [\"clippy\"]\n",
        )
        .unwrap_or_default();
        let par_rep = run_gates(
            &par_dep_cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0")],
                ..CheckFilter::default()
            },
            &exec,
        );
        assert!(!par_rep.passed);
        assert!(
            par_rep
                .results
                .iter()
                .any(|r| r.name == "lint" && r.blocked_by.as_deref() == Some("clippy"))
        );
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
        assert!(after_lines[0].contains("bite-slots/slot-0"));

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

    #[test]
    fn run_gates_parallel_executes_tier0_and_aborts_tier1_on_failure() {
        let dir = temp_dir("run-gates-barrier");
        let t1_marker = dir.join("t1.ran");
        let cfg = RatchetConfig::parse(&format!(
            "[project]\nname = \"bar\"\nschema_version = 1\n[[gate]]\nname = \"t0-fail\"\ntier = \"0\"\ncommand = \"exit 1\"\n[[gate]]\nname = \"t0-ok\"\ntier = \"0\"\ncommand = \"echo ok\"\n[[gate]]\nname = \"t1\"\ntier = \"1\"\ncommand = \"echo ran > '{}'\"\n",
            t1_marker.display()
        ))
        .unwrap_or_default();
        assert_eq!(cfg.gates.len(), 3);
        let report = run_gates(
            &cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0"), String::from("1")],
                ..CheckFilter::default()
            },
            &SystemExecutor,
        );
        assert!(!report.passed);
        assert_eq!(report.results.len(), 2);
        assert!(!t1_marker.exists());

        let shadow_cfg = RatchetConfig::parse(
            "[project]\nname = \"sh\"\nschema_version = 1\n[opt_ins]\nshadow_mode = true\n[[gate]]\nname = \"t0-fail\"\ntier = \"0\"\ncommand = \"exit 1\"\n",
        )
        .unwrap_or_default();
        let shadow_rep = run_gates(
            &shadow_cfg,
            &dir,
            &CheckFilter {
                tiers: vec![String::from("0")],
                ..CheckFilter::default()
            },
            &SystemExecutor,
        );
        assert!(shadow_rep.passed);
        assert!(!shadow_rep.results[0].passed);
        assert!(
            shadow_rep
                .ceiling_warnings
                .iter()
                .any(|w| w.contains("shadow_mode:"))
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
