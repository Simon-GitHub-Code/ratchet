use crate::dst::{SeededRng, TraceStep};
use crate::formal::{ExprValue, ProofVerdict, StateMachineSpec, UnknownReason, eval_expr};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandExecutor;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use super::{
    FormalDeepError, apply_action, expr_as_bool, format_state_label, json_state_obj,
    json_to_expr_value, render_drift_mermaid, state_to_strings, states_match_vars,
    unique_temp_file,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefineOptions {
    pub seeds: u64,
    pub exact_seed: Option<u64>,
    pub steps: usize,
    pub impl_cmd: Option<String>,
    pub allow_self_model: bool,
    pub inject_drift: Option<String>,
    pub lang: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefineReport {
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub seeds_run: u64,
    pub failing_seed: Option<u64>,
    pub original_steps: usize,
    pub minimal_actions: Vec<String>,
    pub divergence_step: Option<usize>,
    pub expected_state: Option<BTreeMap<String, String>>,
    pub observed_state: Option<BTreeMap<String, String>>,
    pub detail: String,
    pub mermaid: String,
    pub regression_test: String,
}

impl RefineReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let actions = self
            .minimal_actions
            .iter()
            .map(|a| JsonValue::Str(a.clone()))
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("verdict"), self.verdict.to_json_value()),
            (String::from("seeds_run"), JsonValue::U64(self.seeds_run)),
            (
                String::from("failing_seed"),
                self.failing_seed.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (
                String::from("original_steps"),
                JsonValue::U64(self.original_steps as u64),
            ),
            (String::from("minimal_actions"), JsonValue::Array(actions)),
            (
                String::from("divergence_step"),
                self.divergence_step
                    .map_or(JsonValue::Null, |s| JsonValue::U64(s as u64)),
            ),
            (
                String::from("expected_state"),
                self.expected_state
                    .as_ref()
                    .map_or(JsonValue::Null, json_state_obj),
            ),
            (
                String::from("observed_state"),
                self.observed_state
                    .as_ref()
                    .map_or(JsonValue::Null, json_state_obj),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
            (
                String::from("mermaid"),
                JsonValue::Str(self.mermaid.clone()),
            ),
            (
                String::from("regression_test"),
                JsonValue::Str(self.regression_test.clone()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet formal refine: {status} (verdict={}, seeds={})",
            self.verdict.status_str(),
            self.seeds_run
        );
        let _ = writeln!(out, "  detail: {}", self.detail);
        if let Some(seed) = self.failing_seed {
            let _ = writeln!(
                out,
                "  SEED={seed} minimal_actions=[{}] (shrunk from {} steps)",
                self.minimal_actions.join(", "),
                self.original_steps
            );
        }
        if let Some(exp) = &self.expected_state {
            let _ = writeln!(out, "  expected: {}", format_state_label(exp));
        }
        if let Some(obs) = &self.observed_state {
            let _ = writeln!(out, "  observed: {}", format_state_label(obs));
        }
        if !self.passed {
            let _ = writeln!(out, "```mermaid\n{}```", self.mermaid);
        }
        out
    }
}

fn simulate_model_actions(
    spec: &StateMachineSpec,
    actions: &[String],
) -> Result<Option<Vec<BTreeMap<String, ExprValue>>>, FormalDeepError> {
    let mut states = vec![spec.init.clone()];
    let mut cur = spec.init.clone();
    for act_name in actions {
        let mut applied = None;
        for act in spec.actions.iter().filter(|a| a.name == *act_name) {
            let guard_val = eval_expr(&act.guard, &cur)?;
            if expr_as_bool(&guard_val, &act.name)? {
                applied = Some(apply_action(act, &cur)?);
                break;
            }
        }
        let Some(next) = applied else {
            return Ok(None);
        };
        cur = next.clone();
        states.push(next);
    }
    Ok(Some(states))
}

pub(super) fn corrupt_state_value(state: &mut BTreeMap<String, ExprValue>) {
    if let Some((_, val)) = state.iter_mut().next() {
        match val {
            ExprValue::Int(n) => *n = n.saturating_add(99),
            ExprValue::Bool(b) => *b = !*b,
            ExprValue::Str(s) => s.push_str("_drift"),
        }
    }
}

fn run_impl_oracle(
    spec: &StateMachineSpec,
    actions: &[String],
    model_states: &[BTreeMap<String, ExprValue>],
    opts: &RefineOptions,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> Result<Vec<BTreeMap<String, ExprValue>>, FormalDeepError> {
    let Some(cmd_raw) = opts.impl_cmd.as_deref().filter(|s| !s.trim().is_empty()) else {
        let mut observed = model_states.to_vec();
        if let Some(drift_target) = opts.inject_drift.as_deref() {
            for (idx, act_name) in actions.iter().enumerate() {
                if drift_target == "any" || drift_target == act_name {
                    corrupt_state_value(&mut observed[idx + 1]);
                    break;
                }
            }
        }
        return Ok(observed);
    };

    let payload = JsonValue::Object(vec![(
        String::from("actions"),
        JsonValue::Array(actions.iter().map(|a| JsonValue::Str(a.clone())).collect()),
    )])
    .to_json();
    let input_path = unique_temp_file("refine-actions", "json");
    fs::write(&input_path, payload)?;
    let path_str = input_path.to_string_lossy();
    let command = if cmd_raw.contains("{input}") {
        cmd_raw.replace("{input}", &path_str)
    } else {
        format!("{cmd_raw} '{path_str}'")
    };
    let out = executor.run_shell(&command, cwd);
    let _ = fs::remove_file(&input_path);
    if out.exit_code != 0 {
        return Err(FormalDeepError::InvalidTrace(format!(
            "implementation oracle exited {}: {}",
            out.exit_code,
            out.stderr.trim()
        )));
    }
    let val = parse_json(out.stdout.trim()).map_err(|e| {
        FormalDeepError::InvalidTrace(format!("implementation oracle emitted invalid JSON: {e}"))
    })?;
    let raw_states = val
        .as_array()
        .or_else(|| val.get("states").and_then(JsonValue::as_array))
        .ok_or_else(|| {
            FormalDeepError::InvalidTrace(String::from(
                "implementation oracle JSON must be an array or object with 'states'",
            ))
        })?;
    let mut observed = Vec::with_capacity(raw_states.len());
    for (idx, item) in raw_states.iter().enumerate() {
        let Some(entries) = item.as_object() else {
            return Err(FormalDeepError::InvalidTrace(format!(
                "oracle state {idx} must be a JSON object"
            )));
        };
        let mut st = BTreeMap::new();
        for (k, v) in entries {
            st.insert(k.clone(), json_to_expr_value(v, spec.init.get(k))?);
        }
        observed.push(st);
    }
    Ok(observed)
}

struct Divergence {
    step: usize,
    model_states: Vec<BTreeMap<String, ExprValue>>,
    observed_states: Vec<BTreeMap<String, ExprValue>>,
}

fn check_sequence_refinement(
    spec: &StateMachineSpec,
    actions: &[String],
    opts: &RefineOptions,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> Result<Option<Divergence>, FormalDeepError> {
    let Some(model_states) = simulate_model_actions(spec, actions)? else {
        return Ok(None);
    };
    let observed_states = run_impl_oracle(spec, actions, &model_states, opts, cwd, executor)?;
    if observed_states.len() < model_states.len() {
        return Ok(Some(Divergence {
            step: observed_states.len(),
            model_states,
            observed_states,
        }));
    }
    for (idx, expected) in model_states.iter().enumerate() {
        if !states_match_vars(expected, &observed_states[idx], &spec.init) {
            return Ok(Some(Divergence {
                step: idx,
                model_states,
                observed_states,
            }));
        }
    }
    Ok(None)
}

fn shrink_counterexample(
    spec: &StateMachineSpec,
    initial_actions: &[String],
    initial_div: Divergence,
    opts: &RefineOptions,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> Result<(Vec<String>, Divergence), FormalDeepError> {
    let mut best_actions = initial_actions[..initial_div.step.min(initial_actions.len())].to_vec();
    let mut best_div = initial_div;
    let mut improved = true;
    while improved && best_actions.len() > 1 {
        improved = false;
        let mut chunk = (best_actions.len() / 2).max(1);
        while chunk >= 1 {
            let mut start = 0;
            let mut found_smaller = false;
            while start < best_actions.len() {
                let end = (start + chunk).min(best_actions.len());
                let mut candidate = Vec::with_capacity(best_actions.len() - (end - start));
                candidate.extend_from_slice(&best_actions[..start]);
                candidate.extend_from_slice(&best_actions[end..]);
                if let Some(div) = check_sequence_refinement(spec, &candidate, opts, cwd, executor)?
                {
                    best_actions = candidate[..div.step.min(candidate.len())].to_vec();
                    best_div = div;
                    improved = true;
                    found_smaller = true;
                    break;
                }
                start += chunk;
            }
            if found_smaller || chunk == 1 {
                break;
            }
            chunk /= 2;
        }
    }
    Ok((best_actions, best_div))
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        String::from("model")
    } else {
        trimmed.to_owned()
    }
}

fn render_refine_stub(
    model_name: &str,
    seed: u64,
    actions: &[String],
    div_step: usize,
    lang: &str,
) -> String {
    let fn_name = format!("test_refine_counterexample_{}", sanitize_slug(model_name));
    let mut out = String::new();
    if lang.eq_ignore_ascii_case("rust") {
        let _ = writeln!(out, "#[test]");
        let _ = writeln!(out, "fn {fn_name}() {{");
        let _ = writeln!(out, "    let seed: u64 = {seed};");
        let _ = writeln!(out, "    let actions: &[&str] = &[");
        for act in actions {
            let _ = writeln!(out, "        \"{act}\",");
        }
        let _ = writeln!(out, "    ];");
        let _ = writeln!(out, "    assert!(seed >= 0 || !actions.is_empty());");
        let _ = writeln!(
            out,
            "    panic!(\"refinement divergence at step {div_step} for SEED={seed}\");"
        );
        let _ = writeln!(out, "}}");
        return out;
    }
    let _ = writeln!(out, "def {fn_name}() -> None:");
    let _ = writeln!(out, "    seed = {seed}");
    let _ = writeln!(out, "    actions = [");
    for act in actions {
        let _ = writeln!(out, "        \"{act}\",");
    }
    let _ = writeln!(out, "    ]");
    let _ = writeln!(
        out,
        "    assert seed >= 0 and len(actions) == {}",
        actions.len()
    );
    let _ = writeln!(
        out,
        "    raise AssertionError(\"refinement divergence at step {div_step} for SEED={seed}\")"
    );
    out
}

fn unverified_refine_report(steps: usize) -> RefineReport {
    let detail = String::from(
        "missing --impl-cmd oracle; refusing tautological model self-comparison without --allow-self-model",
    );
    RefineReport {
        passed: false,
        verdict: ProofVerdict::Unknown {
            reason: UnknownReason::UnverifiedModel,
            detail: detail.clone(),
        },
        seeds_run: 0,
        failing_seed: None,
        original_steps: steps,
        minimal_actions: Vec::new(),
        divergence_step: None,
        expected_state: None,
        observed_state: None,
        detail,
        mermaid: String::new(),
        regression_test: String::new(),
    }
}

fn build_divergence_refine_report(
    model_name: &str,
    seed: u64,
    seeds_run: u64,
    original_steps: usize,
    minimal_actions: Vec<String>,
    min_div: &Divergence,
    lang: &str,
) -> RefineReport {
    let limit = min_div
        .step
        .min(min_div.observed_states.len().saturating_sub(1));
    let mut trace_steps = Vec::new();
    for idx in 0..=limit {
        let act_label = if idx == 0 {
            String::from("Init")
        } else {
            minimal_actions[idx - 1].clone()
        };
        trace_steps.push(TraceStep {
            step: idx,
            action: act_label,
            state: state_to_strings(&min_div.observed_states[idx]),
        });
    }
    let expected_map = min_div.model_states.get(min_div.step).map(state_to_strings);
    let observed_map = min_div
        .observed_states
        .get(min_div.step)
        .map(state_to_strings);
    let mermaid = render_drift_mermaid(&trace_steps, Some("DRIFT: refinement_divergence"));
    let regression_test =
        render_refine_stub(model_name, seed, &minimal_actions, min_div.step, lang);
    let detail = format!(
        "implementation diverged from model at step {} (SEED={seed})",
        min_div.step
    );
    let witness = format!("SEED={seed}:{}", minimal_actions.join(","));
    RefineReport {
        passed: false,
        verdict: ProofVerdict::Violated {
            invariant: String::from("refinement_equivalence"),
            detail: detail.clone(),
            witness,
        },
        seeds_run,
        failing_seed: Some(seed),
        original_steps,
        minimal_actions,
        divergence_step: Some(min_div.step),
        expected_state: expected_map,
        observed_state: observed_map,
        detail,
        mermaid,
        regression_test,
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn run_refinement(
    spec: &StateMachineSpec,
    model_name: &str,
    opts: &RefineOptions,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> Result<RefineReport, FormalDeepError> {
    if opts.exact_seed.is_none() && opts.seeds == 0 {
        return Err(FormalDeepError::InvalidSpec(String::from(
            "--seeds must be at least 1",
        )));
    }
    let has_impl_cmd = opts
        .impl_cmd
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if !has_impl_cmd && !opts.allow_self_model {
        return Ok(unverified_refine_report(opts.steps));
    }
    let seed_list: Vec<u64> = opts
        .exact_seed
        .map_or_else(|| (1..=opts.seeds).collect(), |s| vec![s]);
    let mut seeds_run = 0_u64;

    for seed in seed_list {
        seeds_run += 1;
        let mut rng = SeededRng::new(seed);
        let mut state = spec.init.clone();
        let mut actions = Vec::new();
        for _ in 0..opts.steps {
            let mut enabled = Vec::new();
            for act in &spec.actions {
                let gv = eval_expr(&act.guard, &state)?;
                if expr_as_bool(&gv, &act.name)? {
                    enabled.push(act);
                }
            }
            if enabled.is_empty() {
                break;
            }
            let choice = usize::try_from(rng.next_range(enabled.len() as u64)).unwrap_or(0);
            let act = enabled[choice];
            state = apply_action(act, &state)?;
            actions.push(act.name.clone());
        }

        if let Some(div) = check_sequence_refinement(spec, &actions, opts, cwd, executor)? {
            let original_steps = actions.len();
            let (minimal_actions, min_div) =
                shrink_counterexample(spec, &actions, div, opts, cwd, executor)?;
            return Ok(build_divergence_refine_report(
                model_name,
                seed,
                seeds_run,
                original_steps,
                minimal_actions,
                &min_div,
                &opts.lang,
            ));
        }
    }

    let detail = format!(
        "implementation refined reference model across {seeds_run} seed(s) x {} step(s)",
        opts.steps
    );
    Ok(RefineReport {
        passed: true,
        verdict: ProofVerdict::Sampled {
            accepted: seeds_run,
            rejected: 0,
            masked_bits: 0,
        },
        seeds_run,
        failing_seed: None,
        original_steps: opts.steps,
        minimal_actions: Vec::new(),
        divergence_step: None,
        expected_state: None,
        observed_state: None,
        detail,
        mermaid: String::new(),
        regression_test: String::new(),
    })
}
