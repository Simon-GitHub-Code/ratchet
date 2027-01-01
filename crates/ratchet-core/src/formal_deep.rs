use crate::dst::TraceStep;
use crate::formal::{
    ActionSpec, ExprValue, FormalError, StateMachineSpec, eval_expr, parse_tla_spec,
    parse_toml_spec,
};
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;

mod policy;
mod refine;

use policy::unique_temp_file;
pub use policy::{
    BinOp, PolicyExpr, PolicyProperty, PolicyReport, PolicyRule, PolicySpec, PolicyViolation,
    eval_policy_expr, parse_policy_expr, parse_policy_spec, render_smt_lib2, verify_policy,
};
pub use refine::{RefineOptions, RefineReport, run_refinement};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormalDeepError {
    InvalidSpec(String),
    InvalidTrace(String),
    InvalidPolicy(String),
    InvalidLedger(String),
    Io(String),
}

impl fmt::Display for FormalDeepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid formal spec: {msg}"),
            Self::InvalidTrace(msg) => write!(f, "invalid runtime trace: {msg}"),
            Self::InvalidPolicy(msg) => write!(f, "invalid policy spec: {msg}"),
            Self::InvalidLedger(msg) => write!(f, "invalid ledger spec: {msg}"),
            Self::Io(msg) => write!(f, "formal deep I/O error: {msg}"),
        }
    }
}

impl std::error::Error for FormalDeepError {}

impl From<FormalError> for FormalDeepError {
    fn from(err: FormalError) -> Self {
        Self::InvalidSpec(err.to_string())
    }
}

impl From<std::io::Error> for FormalDeepError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

pub(super) fn expr_as_bool(val: &ExprValue, ctx: &str) -> Result<bool, FormalDeepError> {
    match val {
        ExprValue::Bool(b) => Ok(*b),
        _ => Err(FormalDeepError::InvalidSpec(format!(
            "{ctx}: expected boolean, got {}",
            val.display_str()
        ))),
    }
}

pub(super) fn expr_as_int(val: &ExprValue, ctx: &str) -> Result<i64, FormalDeepError> {
    match val {
        ExprValue::Int(n) => Ok(*n),
        _ => Err(FormalDeepError::InvalidPolicy(format!(
            "{ctx}: expected integer, got {}",
            val.display_str()
        ))),
    }
}

pub(super) fn state_to_strings(state: &BTreeMap<String, ExprValue>) -> BTreeMap<String, String> {
    state
        .iter()
        .map(|(k, v)| (k.clone(), v.display_str()))
        .collect()
}

pub(super) fn format_state_label(state: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::with_capacity(state.len());
    for (k, v) in state {
        parts.push(format!("{k}={v}"));
    }
    parts.join(", ")
}

pub(super) fn json_state_obj(state: &BTreeMap<String, String>) -> JsonValue {
    JsonValue::Object(
        state
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
            .collect(),
    )
}

#[must_use]
pub fn render_drift_mermaid(steps: &[TraceStep], badge: Option<&str>) -> String {
    let mut out = String::from("stateDiagram-v2\n");
    let last_idx = steps.len().saturating_sub(1);
    for (idx, step) in steps.iter().enumerate() {
        let node = format!("S{idx}");
        let summary = format_state_label(&step.state).replace('"', "'");
        let suffix = if idx == last_idx {
            badge.map_or_else(String::new, |b| format!(" [{b}]"))
        } else {
            String::new()
        };
        let _ = writeln!(out, "    state \"{node}: {summary}{suffix}\" as {node}");
        if idx == 0 {
            let _ = writeln!(out, "    [*] --> {node}: {}", step.action);
        } else {
            let prev = format!("S{}", idx - 1);
            let _ = writeln!(out, "    {prev} --> {node}: {}", step.action);
        }
    }
    if !steps.is_empty() {
        let _ = writeln!(out, "    S{last_idx} --> [*]");
    }
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn load_state_machine_spec(path: &Path) -> Result<StateMachineSpec, FormalDeepError> {
    let text = fs::read_to_string(path)?;
    let is_tla = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tla"));
    if is_tla {
        Ok(parse_tla_spec(&text, 10_000)?)
    } else {
        Ok(parse_toml_spec(&text, 10_000)?)
    }
}

pub(super) fn json_to_expr_value(
    val: &JsonValue,
    hint: Option<&ExprValue>,
) -> Result<ExprValue, FormalDeepError> {
    match val {
        JsonValue::Bool(b) => Ok(ExprValue::Bool(*b)),
        JsonValue::I64(n) => Ok(ExprValue::Int(*n)),
        JsonValue::U64(n) => i64::try_from(*n)
            .map(ExprValue::Int)
            .map_err(|_| FormalDeepError::InvalidTrace(format!("integer overflow '{n}'"))),
        JsonValue::Str(s) => match hint {
            Some(ExprValue::Bool(_)) => match s.as_str() {
                "true" | "TRUE" => Ok(ExprValue::Bool(true)),
                "false" | "FALSE" => Ok(ExprValue::Bool(false)),
                _ => Ok(ExprValue::Str(s.clone())),
            },
            Some(ExprValue::Int(_)) => s
                .parse::<i64>()
                .map_or_else(|_| Ok(ExprValue::Str(s.clone())), |n| Ok(ExprValue::Int(n))),
            _ => Ok(ExprValue::Str(s.clone())),
        },
        other => Err(FormalDeepError::InvalidTrace(format!(
            "unsupported state value '{}'",
            other.to_json()
        ))),
    }
}

fn parse_trace_step_obj(
    obj: &JsonValue,
    idx: usize,
    init: &BTreeMap<String, ExprValue>,
) -> Result<(String, BTreeMap<String, ExprValue>), FormalDeepError> {
    let action = obj
        .get("action")
        .or_else(|| obj.get("name"))
        .and_then(JsonValue::as_str)
        .map_or_else(
            || {
                if idx == 0 {
                    String::from("Init")
                } else {
                    format!("step_{idx}")
                }
            },
            str::to_owned,
        );
    let raw_state = obj
        .get("state")
        .or_else(|| obj.get("attributes"))
        .ok_or_else(|| {
            FormalDeepError::InvalidTrace(format!(
                "trace step {idx} missing 'state' or 'attributes' object"
            ))
        })?;
    let Some(entries) = raw_state.as_object() else {
        return Err(FormalDeepError::InvalidTrace(format!(
            "trace step {idx} 'state' must be a JSON object"
        )));
    };
    let mut state = BTreeMap::new();
    for (k, v) in entries {
        state.insert(k.clone(), json_to_expr_value(v, init.get(k))?);
    }
    Ok((action, state))
}

type StateMap = BTreeMap<String, ExprValue>;
type ParsedStep = (String, StateMap);

fn parse_runtime_trace(text: &str, init: &StateMap) -> Result<Vec<ParsedStep>, FormalDeepError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FormalDeepError::InvalidTrace(String::from(
            "runtime trace is empty",
        )));
    }
    if let Ok(single) = parse_json(trimmed) {
        if let Some(arr) = single
            .get("steps")
            .or_else(|| single.get("trace"))
            .or_else(|| single.get("states"))
            .and_then(JsonValue::as_array)
        {
            if arr.is_empty() {
                return Err(FormalDeepError::InvalidTrace(String::from(
                    "trace contains zero steps",
                )));
            }
            let mut steps = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                steps.push(parse_trace_step_obj(item, idx, init)?);
            }
            return Ok(steps);
        }
        return Ok(vec![parse_trace_step_obj(&single, 0, init)?]);
    }
    let mut steps = Vec::new();
    for (line_idx, raw_line) in trimmed.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let val = parse_json(line)
            .map_err(|e| FormalDeepError::InvalidTrace(format!("line {}: {e}", line_idx + 1)))?;
        steps.push(parse_trace_step_obj(&val, steps.len(), init)?);
    }
    Ok(steps)
}

pub(super) fn states_match_vars(
    expected: &BTreeMap<String, ExprValue>,
    observed: &BTreeMap<String, ExprValue>,
    vars: &BTreeMap<String, ExprValue>,
) -> bool {
    vars.keys().all(|k| expected.get(k) == observed.get(k))
}

pub(super) fn apply_action(
    action: &ActionSpec,
    state: &BTreeMap<String, ExprValue>,
) -> Result<BTreeMap<String, ExprValue>, FormalDeepError> {
    let mut next = state.clone();
    for (var, rhs) in &action.updates {
        let val = eval_expr(rhs, state)?;
        next.insert(var.clone(), val);
    }
    Ok(next)
}

fn check_spec_invariants(
    spec: &StateMachineSpec,
    state: &BTreeMap<String, ExprValue>,
) -> Result<Option<String>, FormalDeepError> {
    for inv in &spec.invariants {
        let val = eval_expr(&inv.expr, state)?;
        if !expr_as_bool(&val, &inv.name)? {
            return Ok(Some(inv.name.clone()));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceCheckReport {
    pub passed: bool,
    pub steps_checked: usize,
    pub divergence_step: Option<usize>,
    pub failure_kind: Option<String>,
    pub violated_invariant: Option<String>,
    pub expected_state: Option<BTreeMap<String, String>>,
    pub observed_state: Option<BTreeMap<String, String>>,
    pub detail: String,
    pub mermaid: String,
}

impl TraceCheckReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("steps_checked"),
                JsonValue::U64(self.steps_checked as u64),
            ),
            (
                String::from("divergence_step"),
                self.divergence_step
                    .map_or(JsonValue::Null, |s| JsonValue::U64(s as u64)),
            ),
            (
                String::from("failure_kind"),
                self.failure_kind
                    .as_ref()
                    .map_or(JsonValue::Null, |k| JsonValue::Str(k.clone())),
            ),
            (
                String::from("violated_invariant"),
                self.violated_invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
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
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet formal trace-check: {status} (steps={})",
            self.steps_checked
        );
        let _ = writeln!(out, "  detail: {}", self.detail);
        if let Some(step) = self.divergence_step {
            let _ = writeln!(out, "  divergence_step: {step}");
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

fn trace_fail(
    steps: &[TraceStep],
    step_idx: usize,
    kind: &str,
    violated_invariant: Option<String>,
    expected_state: Option<BTreeMap<String, String>>,
    observed_state: Option<BTreeMap<String, String>>,
    detail: String,
) -> TraceCheckReport {
    let badge = violated_invariant
        .as_ref()
        .map_or_else(|| format!("DRIFT: {kind}"), |inv| format!("VIOLATES {inv}"));
    let mermaid = render_drift_mermaid(steps, Some(&badge));
    TraceCheckReport {
        passed: false,
        steps_checked: steps.len(),
        divergence_step: Some(step_idx),
        failure_kind: Some(kind.to_owned()),
        violated_invariant,
        expected_state,
        observed_state,
        detail,
        mermaid,
    }
}

fn check_trace_transition(
    spec: &StateMachineSpec,
    idx: usize,
    prev_state: &StateMap,
    action_name: &str,
    next_state: &StateMap,
    rendered_steps: &[TraceStep],
) -> Result<Option<TraceCheckReport>, FormalDeepError> {
    let matching: Vec<&ActionSpec> = spec
        .actions
        .iter()
        .filter(|a| a.name == action_name)
        .collect();
    if matching.is_empty() {
        return Ok(Some(trace_fail(
            rendered_steps,
            idx,
            "unknown_action",
            None,
            None,
            Some(state_to_strings(next_state)),
            format!("step {idx}: action '{action_name}' is not declared in formal spec"),
        )));
    }
    let mut enabled = Vec::new();
    for act in matching {
        let guard_val = eval_expr(&act.guard, prev_state)?;
        if expr_as_bool(&guard_val, &act.name)? {
            enabled.push(act);
        }
    }
    if enabled.is_empty() {
        return Ok(Some(trace_fail(
            rendered_steps,
            idx,
            "guard_violation",
            None,
            None,
            Some(state_to_strings(next_state)),
            format!(
                "step {idx}: guard for action '{action_name}' did not hold in step {}",
                idx - 1
            ),
        )));
    }
    let mut first_expected: Option<StateMap> = None;
    for act in enabled {
        let expected = apply_action(act, prev_state)?;
        if states_match_vars(&expected, next_state, &spec.init) {
            if let Some(inv) = check_spec_invariants(spec, next_state)? {
                return Ok(Some(trace_fail(
                    rendered_steps,
                    idx,
                    "invariant_violation",
                    Some(inv.clone()),
                    None,
                    Some(state_to_strings(next_state)),
                    format!("step {idx} after '{action_name}' violates invariant '{inv}'"),
                )));
            }
            return Ok(None);
        }
        first_expected.get_or_insert(expected);
    }
    let exp_map = first_expected.as_ref().map(state_to_strings);
    let obs_map = state_to_strings(next_state);
    let exp_text = exp_map
        .as_ref()
        .map_or_else(String::new, format_state_label);
    Ok(Some(trace_fail(
        rendered_steps,
        idx,
        "state_mismatch",
        None,
        exp_map,
        Some(obs_map.clone()),
        format!(
            "step {idx} after '{action_name}': expected ({exp_text}), observed ({})",
            format_state_label(&obs_map)
        ),
    )))
}

#[allow(clippy::missing_errors_doc)]
pub fn check_runtime_trace(
    spec: &StateMachineSpec,
    trace_text: &str,
) -> Result<TraceCheckReport, FormalDeepError> {
    let parsed = parse_runtime_trace(trace_text, &spec.init)?;
    let mut rendered_steps = Vec::with_capacity(parsed.len());

    let (init_action, init_state) = &parsed[0];
    rendered_steps.push(TraceStep {
        step: 0,
        action: init_action.clone(),
        state: state_to_strings(init_state),
    });
    if !states_match_vars(&spec.init, init_state, &spec.init) {
        let exp = state_to_strings(&spec.init);
        let obs = state_to_strings(init_state);
        return Ok(trace_fail(
            &rendered_steps,
            0,
            "init_mismatch",
            None,
            Some(exp.clone()),
            Some(obs.clone()),
            format!(
                "step 0 violates Init: expected ({}), observed ({})",
                format_state_label(&exp),
                format_state_label(&obs)
            ),
        ));
    }
    if let Some(inv) = check_spec_invariants(spec, init_state)? {
        let obs = state_to_strings(init_state);
        return Ok(trace_fail(
            &rendered_steps,
            0,
            "invariant_violation",
            Some(inv.clone()),
            None,
            Some(obs),
            format!("step 0 violates invariant '{inv}'"),
        ));
    }

    for idx in 1..parsed.len() {
        let prev_state = &parsed[idx - 1].1;
        let (action_name, next_state) = &parsed[idx];
        rendered_steps.push(TraceStep {
            step: idx,
            action: action_name.clone(),
            state: state_to_strings(next_state),
        });
        if let Some(fail) = check_trace_transition(
            spec,
            idx,
            prev_state,
            action_name,
            next_state,
            &rendered_steps,
        )? {
            return Ok(fail);
        }
    }

    let mermaid = render_drift_mermaid(&rendered_steps, None);
    Ok(TraceCheckReport {
        passed: true,
        steps_checked: rendered_steps.len(),
        divergence_step: None,
        failure_kind: None,
        violated_invariant: None,
        expected_state: None,
        observed_state: None,
        detail: format!(
            "all {} runtime step(s) conformed to formal spec and {} invariant(s)",
            rendered_steps.len(),
            spec.invariants.len()
        ),
        mermaid,
    })
}

const fn gcd_i128(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational {
    pub num: i128,
    pub den: i128,
}

impl Rational {
    #[must_use]
    pub const fn new(num: i128, den: i128) -> Self {
        let (n, d) = if den < 0 { (-num, -den) } else { (num, den) };
        let g = gcd_i128(n, d);
        Self {
            num: n / g,
            den: d / g,
        }
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, FormalDeepError> {
        let s = raw.trim();
        if let Some((a, b)) = s.split_once('/') {
            let num: i128 = a.trim().parse().map_err(|_| {
                FormalDeepError::InvalidLedger(format!("invalid rational numerator '{raw}'"))
            })?;
            let den: i128 = b.trim().parse().map_err(|_| {
                FormalDeepError::InvalidLedger(format!("invalid rational denominator '{raw}'"))
            })?;
            if den == 0 {
                return Err(FormalDeepError::InvalidLedger(String::from(
                    "rational denominator must not be zero",
                )));
            }
            return Ok(Self::new(num, den));
        }
        if let Some((whole, frac)) = s.split_once('.') {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return Err(FormalDeepError::InvalidLedger(format!(
                    "invalid decimal rational '{raw}'"
                )));
            }
            let scale = u32::try_from(frac.len())
                .ok()
                .and_then(|exp| 10_i128.checked_pow(exp))
                .ok_or_else(|| {
                    FormalDeepError::InvalidLedger(format!("invalid decimal fraction '{raw}'"))
                })?;
            let neg = whole.starts_with('-');
            let whole_digits = whole.strip_prefix('-').unwrap_or(whole);
            let w: i128 = whole_digits.parse().map_err(|_| {
                FormalDeepError::InvalidLedger(format!("invalid decimal integer part '{raw}'"))
            })?;
            let f: i128 = frac.parse().unwrap_or(0);
            let combined = w
                .checked_mul(scale)
                .and_then(|scaled| scaled.checked_add(f))
                .ok_or_else(|| {
                    FormalDeepError::InvalidLedger(format!("decimal rational overflow '{raw}'"))
                })?;
            return Ok(Self::new(if neg { -combined } else { combined }, scale));
        }
        let n: i128 = s.parse().map_err(|_| {
            FormalDeepError::InvalidLedger(format!("invalid exact integer '{raw}'"))
        })?;
        Ok(Self { num: n, den: 1 })
    }

    #[must_use]
    pub const fn sub(self, other: Self) -> Self {
        Self::new(
            self.num * other.den - other.num * self.den,
            self.den * other.den,
        )
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LedgerAccount {
    balance: i128,
    non_negative: bool,
    last_nonce: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LedgerEntry {
    account: String,
    delta: i128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LedgerTx {
    id: String,
    kind: String,
    nonce_scope: String,
    nonce: Option<u64>,
    expected_exact: Option<Rational>,
    booked_minor_units: Option<i128>,
    entries: Vec<LedgerEntry>,
    float_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConservationReport {
    pub passed: bool,
    pub transactions_checked: usize,
    pub total_supply: i128,
    pub violation_kind: Option<String>,
    pub tx_id: Option<String>,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub drift: Option<String>,
    pub detail: String,
}

impl ConservationReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("transactions_checked"),
                JsonValue::U64(self.transactions_checked as u64),
            ),
            (
                String::from("total_supply"),
                JsonValue::Str(self.total_supply.to_string()),
            ),
            (
                String::from("violation_kind"),
                self.violation_kind
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("tx_id"),
                self.tx_id
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("expected"),
                self.expected
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("actual"),
                self.actual
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("drift"),
                self.drift
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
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
            "ratchet formal conservation: {status} (transactions={}, total_supply={})",
            self.transactions_checked, self.total_supply
        );
        let _ = writeln!(out, "  detail: {}", self.detail);
        if let Some(tx) = &self.tx_id {
            let _ = writeln!(
                out,
                "  tx={tx} expected={} actual={} drift={}",
                self.expected.as_deref().unwrap_or(""),
                self.actual.as_deref().unwrap_or(""),
                self.drift.as_deref().unwrap_or("")
            );
        }
        out
    }
}

fn toml_exact_i128(val: &TomlValue, field: &str) -> Result<Result<i128, String>, FormalDeepError> {
    match val {
        TomlValue::Int(n) => Ok(Ok(i128::from(*n))),
        TomlValue::Str(s) => {
            s.trim().parse::<i128>().map(Ok).map_err(|_| {
                FormalDeepError::InvalidLedger(format!("invalid integer in '{field}'"))
            })
        }
        TomlValue::Float(f) => Ok(Err(format!(
            "floating-point value {f} forbidden in exact-quantity field '{field}'"
        ))),
        _ => Err(FormalDeepError::InvalidLedger(format!(
            "field '{field}' must be an exact integer"
        ))),
    }
}

fn json_exact_i128(val: &JsonValue, field: &str) -> Result<Result<i128, String>, FormalDeepError> {
    match val {
        JsonValue::I64(n) => Ok(Ok(i128::from(*n))),
        JsonValue::U64(n) => Ok(Ok(i128::from(*n))),
        JsonValue::Str(s) => {
            s.trim().parse::<i128>().map(Ok).map_err(|_| {
                FormalDeepError::InvalidLedger(format!("invalid integer in '{field}'"))
            })
        }
        JsonValue::Float(raw) => Ok(Err(format!(
            "floating-point value {raw} forbidden in exact-quantity field '{field}'"
        ))),
        _ => Err(FormalDeepError::InvalidLedger(format!(
            "field '{field}' must be an exact integer"
        ))),
    }
}

fn float_tx(
    id: String,
    kind: String,
    nonce_scope: String,
    nonce: Option<u64>,
    msg: String,
) -> LedgerTx {
    LedgerTx {
        id,
        kind,
        nonce_scope,
        nonce,
        expected_exact: None,
        booked_minor_units: None,
        entries: Vec::new(),
        float_error: Some(msg),
    }
}

fn parse_toml_tx(
    tbl: &BTreeMap<String, TomlValue>,
    idx: usize,
) -> Result<LedgerTx, FormalDeepError> {
    let id = tbl
        .get("id")
        .and_then(TomlValue::as_str)
        .map_or_else(|| format!("tx-{idx}"), str::to_owned);
    let kind = tbl
        .get("kind")
        .and_then(TomlValue::as_str)
        .unwrap_or("transfer")
        .to_owned();
    let nonce_scope = tbl
        .get("account")
        .and_then(TomlValue::as_str)
        .unwrap_or("_ledger")
        .to_owned();
    let nonce = tbl
        .get("nonce")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok());
    let expected_exact = match tbl.get("expected_exact") {
        Some(TomlValue::Str(s)) => Some(Rational::parse(s)?),
        Some(TomlValue::Int(n)) => Some(Rational::new(i128::from(*n), 1)),
        Some(TomlValue::Float(f)) => {
            return Ok(float_tx(
                id,
                kind,
                nonce_scope,
                nonce,
                format!("floating-point value {f} forbidden in expected_exact"),
            ));
        }
        _ => None,
    };
    let booked_minor_units = if let Some(val) = tbl.get("booked_minor_units") {
        match toml_exact_i128(val, "booked_minor_units")? {
            Ok(n) => Some(n),
            Err(msg) => return Ok(float_tx(id, kind, nonce_scope, nonce, msg)),
        }
    } else {
        None
    };
    let Some(raw_entries) = tbl.get("entries").and_then(TomlValue::as_array) else {
        return Err(FormalDeepError::InvalidLedger(format!(
            "tx '{id}' missing 'entries' array"
        )));
    };
    let mut entries = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let Some(etbl) = entry.as_table() else {
            return Err(FormalDeepError::InvalidLedger(format!(
                "tx '{id}' entry must be a table"
            )));
        };
        let account = etbl
            .get("account")
            .and_then(TomlValue::as_str)
            .ok_or_else(|| {
                FormalDeepError::InvalidLedger(format!("tx '{id}' entry missing 'account'"))
            })?
            .to_owned();
        let delta_val = etbl.get("delta").ok_or_else(|| {
            FormalDeepError::InvalidLedger(format!("tx '{id}' entry missing 'delta'"))
        })?;
        match toml_exact_i128(delta_val, "delta")? {
            Ok(delta) => entries.push(LedgerEntry { account, delta }),
            Err(msg) => return Ok(float_tx(id, kind, nonce_scope, nonce, msg)),
        }
    }
    Ok(LedgerTx {
        id,
        kind,
        nonce_scope,
        nonce,
        expected_exact,
        booked_minor_units,
        entries,
        float_error: None,
    })
}

fn parse_json_tx(obj: &JsonValue, idx: usize) -> Result<LedgerTx, FormalDeepError> {
    let id = obj
        .get("id")
        .and_then(JsonValue::as_str)
        .map_or_else(|| format!("tx-{idx}"), str::to_owned);
    let kind = obj
        .get("kind")
        .and_then(JsonValue::as_str)
        .unwrap_or("transfer")
        .to_owned();
    let nonce_scope = obj
        .get("account")
        .and_then(JsonValue::as_str)
        .unwrap_or("_ledger")
        .to_owned();
    let nonce = obj.get("nonce").and_then(JsonValue::as_u64);
    let expected_exact = match obj.get("expected_exact") {
        Some(JsonValue::Str(s)) => Some(Rational::parse(s)?),
        Some(JsonValue::I64(n)) => Some(Rational::new(i128::from(*n), 1)),
        Some(JsonValue::U64(n)) => Some(Rational::new(i128::from(*n), 1)),
        Some(JsonValue::Float(raw)) => {
            return Ok(LedgerTx {
                id,
                kind,
                nonce_scope,
                nonce,
                expected_exact: None,
                booked_minor_units: None,
                entries: Vec::new(),
                float_error: Some(format!(
                    "floating-point value {raw} forbidden in expected_exact"
                )),
            });
        }
        _ => None,
    };
    let booked_minor_units = if let Some(val) = obj.get("booked_minor_units") {
        match json_exact_i128(val, "booked_minor_units")? {
            Ok(n) => Some(n),
            Err(msg) => {
                return Ok(LedgerTx {
                    id,
                    kind,
                    nonce_scope,
                    nonce,
                    expected_exact,
                    booked_minor_units: None,
                    entries: Vec::new(),
                    float_error: Some(msg),
                });
            }
        }
    } else {
        None
    };
    let Some(raw_entries) = obj.get("entries").and_then(JsonValue::as_array) else {
        return Err(FormalDeepError::InvalidLedger(format!(
            "tx '{id}' missing 'entries' array"
        )));
    };
    let mut entries = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let account = entry
            .get("account")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                FormalDeepError::InvalidLedger(format!("tx '{id}' entry missing 'account'"))
            })?
            .to_owned();
        let delta_val = entry.get("delta").ok_or_else(|| {
            FormalDeepError::InvalidLedger(format!("tx '{id}' entry missing 'delta'"))
        })?;
        match json_exact_i128(delta_val, "delta")? {
            Ok(delta) => entries.push(LedgerEntry { account, delta }),
            Err(msg) => {
                return Ok(LedgerTx {
                    id,
                    kind,
                    nonce_scope,
                    nonce,
                    expected_exact,
                    booked_minor_units,
                    entries,
                    float_error: Some(msg),
                });
            }
        }
    }
    Ok(LedgerTx {
        id,
        kind,
        nonce_scope,
        nonce,
        expected_exact,
        booked_minor_units,
        entries,
        float_error: None,
    })
}

struct ConservationFail<'a> {
    checked: usize,
    supply: i128,
    kind: &'a str,
    tx_id: &'a str,
    expected: String,
    actual: String,
    drift: String,
    detail: String,
}

fn conservation_fail(info: ConservationFail<'_>) -> ConservationReport {
    ConservationReport {
        passed: false,
        transactions_checked: info.checked,
        total_supply: info.supply,
        violation_kind: Some(info.kind.to_owned()),
        tx_id: Some(info.tx_id.to_owned()),
        expected: Some(info.expected),
        actual: Some(info.actual),
        drift: Some(info.drift),
        detail: info.detail,
    }
}

fn total_supply(accounts: &BTreeMap<String, LedgerAccount>) -> i128 {
    accounts.values().map(|a| a.balance).sum()
}

fn check_tx_precision_and_nonce(
    nonces: &mut BTreeMap<String, u64>,
    checked: usize,
    supply_before: i128,
    tx: &LedgerTx,
) -> Option<ConservationReport> {
    if let Some(msg) = &tx.float_error {
        return Some(conservation_fail(ConservationFail {
            checked,
            supply: supply_before,
            kind: "conservation-leak",
            tx_id: &tx.id,
            expected: String::from("exact integer"),
            actual: String::from("float"),
            drift: String::from("precision-loss"),
            detail: format!("tx '{}': {msg}", tx.id),
        }));
    }
    if let Some(exp) = tx.expected_exact {
        let booked = tx.booked_minor_units.unwrap_or_else(|| {
            tx.entries
                .iter()
                .filter(|e| e.delta > 0)
                .map(|e| e.delta)
                .sum()
        });
        let actual_rat = Rational::new(booked, 1);
        if exp != actual_rat {
            let drift = exp.sub(actual_rat);
            return Some(conservation_fail(ConservationFail {
                checked,
                supply: supply_before,
                kind: "conservation-leak",
                tx_id: &tx.id,
                expected: exp.to_string(),
                actual: booked.to_string(),
                drift: drift.to_string(),
                detail: format!(
                    "tx '{}' conservation-leak: expected={exp} actual={booked} drift={drift}",
                    tx.id
                ),
            }));
        }
    }
    if let Some(nonce) = tx.nonce {
        let expected_nonce = nonces.get(&tx.nonce_scope).map_or(1, |n| n + 1);
        if nonce != expected_nonce {
            let drift = i128::from(nonce) - i128::from(expected_nonce);
            return Some(conservation_fail(ConservationFail {
                checked,
                supply: supply_before,
                kind: "nonce_violation",
                tx_id: &tx.id,
                expected: expected_nonce.to_string(),
                actual: nonce.to_string(),
                drift: drift.to_string(),
                detail: format!(
                    "tx '{}' nonce violation for '{}': expected={expected_nonce} actual={nonce} drift={drift}",
                    tx.id, tx.nonce_scope
                ),
            }));
        }
        nonces.insert(tx.nonce_scope.clone(), nonce);
    }
    None
}

fn verify_single_tx(
    accounts: &mut BTreeMap<String, LedgerAccount>,
    nonces: &mut BTreeMap<String, u64>,
    allow_mint_burn: bool,
    checked: usize,
    tx: &LedgerTx,
) -> Option<ConservationReport> {
    let supply_before = total_supply(accounts);
    if let Some(fail) = check_tx_precision_and_nonce(nonces, checked, supply_before, tx) {
        return Some(fail);
    }
    let debits: i128 = tx
        .entries
        .iter()
        .filter(|e| e.delta < 0)
        .map(|e| -e.delta)
        .sum();
    let credits: i128 = tx
        .entries
        .iter()
        .filter(|e| e.delta > 0)
        .map(|e| e.delta)
        .sum();
    let is_supply_op = tx.kind == "mint" || tx.kind == "burn";
    if is_supply_op && !allow_mint_burn {
        return Some(conservation_fail(ConservationFail {
            checked,
            supply: supply_before,
            kind: "unauthorized_supply_change",
            tx_id: &tx.id,
            expected: String::from("transfer"),
            actual: tx.kind.clone(),
            drift: (credits - debits).to_string(),
            detail: format!(
                "tx '{}' attempted '{}' while allow_mint_burn is false",
                tx.id, tx.kind
            ),
        }));
    }
    if !is_supply_op && debits != credits {
        let drift = credits - debits;
        return Some(conservation_fail(ConservationFail {
            checked,
            supply: supply_before,
            kind: "double_entry_imbalance",
            tx_id: &tx.id,
            expected: debits.to_string(),
            actual: credits.to_string(),
            drift: drift.to_string(),
            detail: format!(
                "tx '{}' double-entry imbalance: expected={debits} actual={credits} drift={drift}",
                tx.id
            ),
        }));
    }
    for entry in &tx.entries {
        let acct = accounts
            .entry(entry.account.clone())
            .or_insert(LedgerAccount {
                balance: 0,
                non_negative: true,
                last_nonce: None,
            });
        acct.balance += entry.delta;
    }
    for (name, acct) in accounts.iter() {
        if acct.non_negative && acct.balance < 0 {
            return Some(conservation_fail(ConservationFail {
                checked,
                supply: total_supply(accounts),
                kind: "negative_balance",
                tx_id: &tx.id,
                expected: String::from(">= 0"),
                actual: acct.balance.to_string(),
                drift: acct.balance.to_string(),
                detail: format!(
                    "tx '{}' drove non-negative account '{name}' to {}",
                    tx.id, acct.balance
                ),
            }));
        }
    }
    None
}

fn verify_ledger(
    mut accounts: BTreeMap<String, LedgerAccount>,
    allow_mint_burn: bool,
    txs: &[LedgerTx],
) -> ConservationReport {
    let mut nonces: BTreeMap<String, u64> = accounts
        .iter()
        .filter_map(|(k, v)| v.last_nonce.map(|n| (k.clone(), n)))
        .collect();
    for (idx, tx) in txs.iter().enumerate() {
        if let Some(fail) =
            verify_single_tx(&mut accounts, &mut nonces, allow_mint_burn, idx + 1, tx)
        {
            return fail;
        }
    }
    let final_supply = total_supply(&accounts);
    ConservationReport {
        passed: true,
        transactions_checked: txs.len(),
        total_supply: final_supply,
        violation_kind: None,
        tx_id: None,
        expected: None,
        actual: None,
        drift: None,
        detail: format!(
            "all {} transaction(s) preserved double-entry, exact-arithmetic, nonce, and supply conservation (supply={final_supply})",
            txs.len()
        ),
    }
}

fn parse_jsonl_ledger(
    text: &str,
    accounts: &mut BTreeMap<String, LedgerAccount>,
    allow_mint_burn: &mut bool,
) -> Result<Vec<LedgerTx>, FormalDeepError> {
    let mut txs = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let val = parse_json(line)
            .map_err(|e| FormalDeepError::InvalidLedger(format!("line {}: {e}", idx + 1)))?;
        if val.get("type").and_then(JsonValue::as_str) == Some("init") {
            if let Some(allow) = val.get("allow_mint_burn").and_then(JsonValue::as_bool) {
                *allow_mint_burn = allow;
            }
            if let Some(accts) = val.get("accounts").and_then(JsonValue::as_object) {
                for (name, spec) in accts {
                    let bal_val = spec.get("balance").unwrap_or(spec);
                    let balance = match json_exact_i128(bal_val, name)? {
                        Ok(n) => n,
                        Err(msg) => return Err(FormalDeepError::InvalidLedger(msg)),
                    };
                    let non_negative = spec
                        .get("non_negative")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(true);
                    let last_nonce = spec.get("nonce").and_then(JsonValue::as_u64);
                    accounts.insert(
                        name.clone(),
                        LedgerAccount {
                            balance,
                            non_negative,
                            last_nonce,
                        },
                    );
                }
            }
            continue;
        }
        txs.push(parse_json_tx(&val, txs.len())?);
    }
    Ok(txs)
}

#[allow(clippy::missing_errors_doc)]
pub fn check_conservation(
    spec_text: &str,
    is_jsonl: bool,
    extra_tx_jsonl: Option<&str>,
) -> Result<ConservationReport, FormalDeepError> {
    let mut accounts: BTreeMap<String, LedgerAccount> = BTreeMap::new();
    let mut allow_mint_burn = false;
    let mut txs: Vec<LedgerTx> = Vec::new();

    if is_jsonl {
        txs = parse_jsonl_ledger(spec_text, &mut accounts, &mut allow_mint_burn)?;
    } else {
        let parsed =
            parse_toml(spec_text).map_err(|e| FormalDeepError::InvalidLedger(e.to_string()))?;
        allow_mint_burn = parsed
            .get("allow_mint_burn")
            .and_then(TomlValue::as_bool)
            .unwrap_or(false);
        if let Some(acct_tbl) = parsed.get("accounts").and_then(TomlValue::as_table) {
            for (name, val) in acct_tbl {
                if let Some(tbl) = val.as_table() {
                    let bal_val = tbl.get("balance").ok_or_else(|| {
                        FormalDeepError::InvalidLedger(format!(
                            "account '{name}' missing 'balance'"
                        ))
                    })?;
                    let balance = match toml_exact_i128(bal_val, name)? {
                        Ok(n) => n,
                        Err(msg) => return Err(FormalDeepError::InvalidLedger(msg)),
                    };
                    let non_negative = tbl
                        .get("non_negative")
                        .and_then(TomlValue::as_bool)
                        .unwrap_or(true);
                    let last_nonce = tbl
                        .get("nonce")
                        .and_then(TomlValue::as_i64)
                        .and_then(|v| u64::try_from(v).ok());
                    accounts.insert(
                        name.clone(),
                        LedgerAccount {
                            balance,
                            non_negative,
                            last_nonce,
                        },
                    );
                } else {
                    let balance = match toml_exact_i128(val, name)? {
                        Ok(n) => n,
                        Err(msg) => return Err(FormalDeepError::InvalidLedger(msg)),
                    };
                    accounts.insert(
                        name.clone(),
                        LedgerAccount {
                            balance,
                            non_negative: true,
                            last_nonce: None,
                        },
                    );
                }
            }
        }
        if let Some(raw_txs) = parsed.get("tx").and_then(TomlValue::as_array) {
            for (idx, item) in raw_txs.iter().enumerate() {
                let Some(tbl) = item.as_table() else {
                    return Err(FormalDeepError::InvalidLedger(String::from(
                        "[[tx]] entry must be a table",
                    )));
                };
                txs.push(parse_toml_tx(tbl, idx)?);
            }
        }
    }

    if let Some(extra) = extra_tx_jsonl {
        let mut more = parse_jsonl_ledger(extra, &mut accounts, &mut allow_mint_burn)?;
        txs.append(&mut more);
    }

    Ok(verify_ledger(accounts, allow_mint_burn, &txs))
}

#[cfg(test)]
use policy::expr_to_smt;
#[cfg(test)]
use refine::corrupt_state_value;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::formal::{ExprValue, ProofVerdict, UnknownReason, parse_toml_spec};
    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        FormalDeepError, PolicyExpr, Rational, RefineOptions, check_conservation,
        check_runtime_trace, corrupt_state_value, eval_policy_expr, expr_to_smt,
        load_state_machine_spec, parse_policy_expr, parse_policy_spec, render_drift_mermaid,
        render_smt_lib2, run_refinement, verify_policy,
    };

    type TestResult = Result<(), Box<dyn Error>>;

    struct StubExec {
        code: i32,
        out: String,
        err: String,
    }

    impl CommandExecutor for StubExec {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.out.clone(),
                stderr: self.err.clone(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, _program: &str, _args: &[&str], cwd: &Path) -> CommandOutput {
            self.run_shell("", cwd)
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-formal-deep-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    const LOCK_SPEC: &str = "\
max_states = 500
[init]
locked = false
count = 0
mode = \"idle\"

[[action]]
name = \"acquire\"
guard = \"locked == false && count < 2\"
updates = [\"locked = true\", \"count = count + 1\", \"mode = \\\"held\\\"\"]

[[action]]
name = \"release\"
guard = \"locked == true\"
updates = [\"locked = false\", \"mode = \\\"idle\\\"\"]

[[invariant]]
name = \"bounded_count\"
expr = \"count <= 2\"
";

    #[test]
    fn trace_check_passes_and_catches_all_drift_modes() -> TestResult {
        let dir = temp_dir("trace");
        let spec_path = dir.join("lock.toml");
        fs::write(&spec_path, LOCK_SPEC)?;
        let spec = load_state_machine_spec(&spec_path)?;

        let tla_path = dir.join("lock.tla");
        let tla_src =
            "Init == x = 0\nInc == x < 2 /\\ x' = x + 1\nNext == Inc\nInvBound == x <= 2\n";
        fs::write(&tla_path, tla_src)?;
        assert!(load_state_machine_spec(&tla_path).is_ok());
        assert!(load_state_machine_spec(&dir.join("missing.toml")).is_err());
        let bad_spec = dir.join("bad.toml");
        fs::write(&bad_spec, "not = [")?;
        assert!(load_state_machine_spec(&bad_spec).is_err());

        let ok_jsonl = "\
{\"step\": 0, \"action\": \"Init\", \"state\": {\"locked\": false, \"count\": 0, \"mode\": \"idle\"}}\n\
{\"name\": \"acquire\", \"attributes\": {\"locked\": \"true\", \"count\": \"1\", \"mode\": \"held\"}}\n\
{\"name\": \"release\", \"attributes\": {\"locked\": \"false\", \"count\": 1, \"mode\": \"idle\"}}\n";
        let rep = check_runtime_trace(&spec, ok_jsonl)?;
        assert!(rep.passed);
        assert_eq!(rep.steps_checked, 3);
        assert!(rep.to_json().contains("\"passed\":true"));
        assert!(rep.format_text().contains("trace-check: pass"));

        let single_json = "{\"steps\":[{\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}},{\"action\":\"acquire\",\"state\":{\"locked\":true,\"count\":1,\"mode\":\"held\"}}]}";
        assert!(check_runtime_trace(&spec, single_json)?.passed);
        let single_obj =
            "{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}";
        assert!(check_runtime_trace(&spec, single_obj)?.passed);

        let init_bad =
            "{\"action\":\"Init\",\"state\":{\"locked\":true,\"count\":-1,\"mode\":\"idle\"}}";
        let init_rep = check_runtime_trace(&spec, init_bad)?;
        assert_eq!(init_rep.failure_kind.as_deref(), Some("init_mismatch"));
        assert!(init_rep.mermaid.contains("DRIFT: init_mismatch"));
        assert!(init_rep.format_text().contains("divergence_step: 0"));
        assert!(init_rep.to_json().contains("init_mismatch"));

        let unknown_act = "\
{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}\n\
{\"action\":\"teleport\",\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}\n";
        assert_eq!(
            check_runtime_trace(&spec, unknown_act)?
                .failure_kind
                .as_deref(),
            Some("unknown_action")
        );

        let guard_bad = "\
{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}\n\
{\"action\":\"release\",\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}\n";
        assert_eq!(
            check_runtime_trace(&spec, guard_bad)?
                .failure_kind
                .as_deref(),
            Some("guard_violation")
        );

        let mismatch = "\
{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}\n\
{\"action\":\"acquire\",\"state\":{\"locked\":true,\"count\":9,\"mode\":\"held\"}}\n";
        assert_eq!(
            check_runtime_trace(&spec, mismatch)?
                .failure_kind
                .as_deref(),
            Some("state_mismatch")
        );
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn trace_check_invariants_and_malformed_inputs() -> TestResult {
        let spec = parse_toml_spec(LOCK_SPEC, 500)?;
        let inv_raw = "[init]\nx = 0\n[[action]]\nname = \"bump\"\nguard = \"true\"\nupdates = [\"x = x + 1\"]\n[[invariant]]\nname = \"cap\"\nexpr = \"x == 0\"\n";
        let inv_spec = parse_toml_spec(inv_raw, 100)?;
        let inv_trace = "{\"action\":\"Init\",\"state\":{\"x\":0}}\n{\"action\":\"bump\",\"state\":{\"x\":1}}\n";
        let inv_rep = check_runtime_trace(&inv_spec, inv_trace)?;
        assert_eq!(inv_rep.violated_invariant.as_deref(), Some("cap"));
        assert!(inv_rep.mermaid.contains("[VIOLATES cap]"));
        assert!(inv_rep.to_json().contains("\"violated_invariant\":\"cap\""));

        let init_inv_raw = "[init]\nx = 5\n[[invariant]]\nname = \"small\"\nexpr = \"x < 2\"\n";
        let init_inv_spec = parse_toml_spec(init_inv_raw, 100)?;
        assert_eq!(
            check_runtime_trace(&init_inv_spec, "{\"action\":\"Init\",\"state\":{\"x\":5}}")?
                .violated_invariant
                .as_deref(),
            Some("small")
        );

        let bad_inv_raw = "[init]\nx = 0\n[[invariant]]\nname = \"not_bool\"\nexpr = \"x + 1\"\n";
        let bad_inv = parse_toml_spec(bad_inv_raw, 100)?;
        assert!(
            check_runtime_trace(&bad_inv, "{\"action\":\"Init\",\"state\":{\"x\":0}}").is_err()
        );

        let bad_guard_raw = "[init]\nx = 0\n[[action]]\nname = \"go\"\nguard = \"x\"\nupdates = [\"x = 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"true\"\n";
        let bad_guard = parse_toml_spec(bad_guard_raw, 100)?;
        assert!(
            check_runtime_trace(
                &bad_guard,
                "{\"action\":\"Init\",\"state\":{\"x\":0}}\n{\"action\":\"go\",\"state\":{\"x\":1}}\n"
            )
            .is_err()
        );

        for bad in [
            "",
            "{\"steps\":[]}",
            "{\"action\":\"Init\"}",
            "{\"action\":\"Init\",\"state\":123}",
            "{\"action\":\"Init\",\"state\":{\"count\":[]}}",
            "{\"action\":\"Init\",\"state\":{\"count\":18446744073709551615}}",
            "{not json",
        ] {
            assert!(check_runtime_trace(&spec, bad).is_err());
        }
        let coerced_trace = "{\"action\":\"Init\",\"state\":{\"locked\":\"bad\",\"count\":\"bad\",\"mode\":\"idle\"}}\n\n{\"state\":{\"locked\":false,\"count\":0,\"mode\":\"idle\"}}";
        let coerced = check_runtime_trace(&spec, coerced_trace)?;
        assert_eq!(coerced.failure_kind.as_deref(), Some("init_mismatch"));
        assert_eq!(render_drift_mermaid(&[], None), "stateDiagram-v2\n");
        Ok(())
    }

    #[test]
    fn policy_verifier_proves_security_invariants_and_equivalence() -> TestResult {
        let dir = temp_dir("policy");
        let clean_policy_text = "\
default = \"deny\"

[domains]
role = [\"anon\", \"member\", \"admin\"]
same_tenant = [false, true]
level = [0, 1]
action = [\"read-only\", \"delete\"]

[[rule]]
name = \"admin_same_tenant\"
effect = \"allow\"
when = 'role == \"admin\" and same_tenant == true and level >= 0'

[[rule]]
name = \"member_read\"
effect = \"allow\"
when = 'role == \"member\" and same_tenant and action == \"read-only\"'

[[property]]
name = \"tenant_isolation\"
expr = \"not same_tenant => not allow\"

[[property]]
name = \"default_deny_anon\"
expr = 'role == \"anon\" => deny'

[[property]]
name = \"no_member_delete\"
expr = '(role == \"member\" and action == \"delete\") => not allow'
";
        let clean = parse_policy_spec(clean_policy_text)?;
        let smt_path = dir.join("out/policy.smt2");
        let ok_exec = StubExec {
            code: 0,
            out: String::from("unsat\n"),
            err: String::new(),
        };
        assert_eq!(ok_exec.run_program("p", &[], &dir).exit_code, 0);
        let solver_a = Some("fake-solver {smt}");
        let smt_out = Some(smt_path.as_path());
        let r = verify_policy(&clean, None, solver_a, smt_out, &dir, &ok_exec)?;
        assert!(r.passed);
        assert_eq!(r.combinations_checked, 24);
        assert!(r.smt_lib2.contains("(set-logic QF_UFLIA)"));
        assert!(r.smt_lib2.contains("(check-sat)"));
        assert!(r.to_json().contains("\"passed\":true"));
        assert!(r.format_text().contains("policy: pass"));
        assert!(smt_path.is_file());

        let leaky_text = clean_policy_text.replace(
            "when = 'role == \"member\" and same_tenant and action == \"read-only\"'",
            "when = 'role == \"member\" and action == \"read-only\"'",
        );
        let leaky = parse_policy_spec(&leaky_text)?;
        let sat_exec = StubExec {
            code: 0,
            out: String::from("sat\n"),
            err: String::new(),
        };
        let solver_b = Some("fake-solver");
        let bad = verify_policy(&leaky, Some(&clean), solver_b, None, &dir, &sat_exec)?;
        assert!(!bad.passed);
        assert!(bad.equivalence_checked);
        assert!(
            bad.violations
                .iter()
                .any(|v| v.property == "tenant_isolation")
        );
        assert!(
            bad.violations
                .iter()
                .any(|v| v.property == "refactor_equivalence")
        );
        assert!(
            bad.violations
                .iter()
                .any(|v| v.property == "external_smt_solver")
        );
        assert!(bad.format_text().contains("[FAIL] tenant_isolation"));
        assert!(bad.to_json().contains("policy-escalation-gap"));
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn policy_expressions_smt_and_validation_errors() -> TestResult {
        let dir = temp_dir("policy-err");
        let ok_exec = StubExec {
            code: 0,
            out: String::from("unsat\n"),
            err: String::new(),
        };
        let single_prop_raw = "default = \"allow\"\n[domains]\nflag = [false, true]\nkind = [\"only\"]\n\
             [[rule]]\neffect = \"deny\"\nwhen = 'not flag or kind == \"extra\"'\n\
             [[property]]\nname = \"p\"\nexpr = \"allow <=> flag\"\n";
        let single_prop = parse_policy_spec(single_prop_raw)?;
        let smt = render_smt_lib2(&single_prop, None);
        assert!(smt.contains("(set-logic QF_UF)"));
        assert!(smt.contains("str_extra"));
        let one_enum_raw =
            "[domains]\nkind = [\"solo\"]\n[[property]]\nname = \"p\"\nexpr = \"not allow\"\n";
        let one_enum = parse_policy_spec(one_enum_raw)?;
        assert!(!render_smt_lib2(&one_enum, None).contains("(assert (distinct"));
        assert!(verify_policy(&one_enum, None, None, None, &dir, &ok_exec)?.passed);
        assert_eq!(expr_to_smt(&PolicyExpr::Lit(ExprValue::Int(-5))), "(- 5)");
        assert!(
            verify_policy(&one_enum, None, None, Some(Path::new("/")), &dir, &ok_exec).is_err()
        );

        let blocker = dir.join("not-dir");
        fs::write(&blocker, "x")?;
        assert!(
            verify_policy(
                &one_enum,
                None,
                None,
                Some(&blocker.join("sub/p.smt2")),
                &dir,
                &ok_exec,
            )
            .is_err()
        );

        let env = BTreeMap::from([
            (String::from("a"), ExprValue::Int(6)),
            (String::from("b"), ExprValue::Int(2)),
            (String::from("ok"), ExprValue::Bool(true)),
        ]);
        for expr_str in [
            "(a + b) * 2 - 4 / 2 + a % 4 == 16 && a > b && b < a && a >= 6 && b <= 2",
            "ok || false",
            "a != b && -b == -2 && a = 6",
            "(ok => ok) <=> true",
            "~(false) /\\ true \\/ false",
            "a /= b",
        ] {
            let ast = parse_policy_expr(expr_str)?;
            assert_ne!(expr_to_smt(&ast), "");
            assert_eq!(eval_policy_expr(&ast, &env)?, ExprValue::Bool(true));
        }

        for bad_expr in [
            "",
            "\"unterm",
            "9999999999999999999999",
            "@",
            "(a",
            "a 1",
            ")",
        ] {
            assert!(parse_policy_expr(bad_expr).is_err());
        }
        for bad_eval in [
            "missing",
            "a / 0",
            "a % 0",
            "ok + 1",
            "a && true",
            "!a",
            "-ok",
        ] {
            let ast = parse_policy_expr(bad_eval)?;
            assert!(eval_policy_expr(&ast, &env).is_err());
        }
        for bad_pol in [
            "not = [",
            "default = \"maybe\"\n[domains]\nx = [true]\n",
            "default = \"deny\"\n",
            "[domains]\n",
            "[domains]\nx = 1\n",
            "[domains]\nx = []\n",
            "[domains]\nx = [1.5]\n",
            "rule = [1]\n[domains]\nx = [true]\n",
            "[domains]\nx = [true]\n[[rule]]\nname = \"r\"\nwhen = \"\"\n",
            "property = [1]\n[domains]\nx = [true]\n",
            "[domains]\nx = [true]\n[[property]]\nname = \"p\"\nexpr = \"\"\n",
        ] {
            assert!(parse_policy_spec(bad_pol).is_err());
        }
        let no_prop = parse_policy_spec("[domains]\nx = [\"dup\"]\ny = [\"dup\"]\n")?;
        assert!(render_smt_lib2(&no_prop, None).contains("(check-sat)"));
        let other_dom = parse_policy_spec("[domains]\ny = [true]\n")?;
        assert!(!render_smt_lib2(&other_dom, None).contains("EnumVal"));
        assert!(verify_policy(&no_prop, None, None, None, &dir, &ok_exec).is_err());
        assert!(verify_policy(&no_prop, Some(&other_dom), None, None, &dir, &ok_exec).is_err());
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn refine_drives_lockstep_and_shrinks_counterexamples() -> TestResult {
        let dir = temp_dir("refine");
        let refine_raw = "[init]\nlocked = false\ncount = 0\n\
             [[action]]\nname = \"noop\"\nguard = \"true\"\nupdates = [\"count = count\"]\n\
             [[action]]\nname = \"acquire\"\nguard = \"locked == false && count < 4\"\n\
             updates = [\"locked = true\", \"count = count + 1\"]\n\
             [[action]]\nname = \"release\"\nguard = \"locked == true\"\nupdates = [\"locked = false\"]\n\
             [[invariant]]\nname = \"cap\"\nexpr = \"count <= 4\"\n";
        let spec = parse_toml_spec(refine_raw, 500)?;
        let stub = StubExec {
            code: 0,
            out: String::new(),
            err: String::new(),
        };

        let unverified_opts = RefineOptions {
            seeds: 4,
            exact_seed: None,
            steps: 10,
            impl_cmd: None,
            allow_self_model: false,
            inject_drift: None,
            lang: String::from("python"),
        };
        let unverified = run_refinement(&spec, "lock", &unverified_opts, &dir, &stub)?;
        assert!(!unverified.passed);
        assert!(matches!(
            unverified.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::UnverifiedModel,
                ..
            }
        ));

        let pass_opts = RefineOptions {
            seeds: 4,
            exact_seed: None,
            steps: 10,
            impl_cmd: None,
            allow_self_model: true,
            inject_drift: None,
            lang: String::from("python"),
        };
        let pass = run_refinement(&spec, "lock", &pass_opts, &dir, &stub)?;
        assert!(pass.passed);
        assert_eq!(pass.seeds_run, 4);
        assert!(pass.format_text().contains("refine: pass"));
        assert!(pass.to_json().contains("\"passed\":true"));

        let fail_opts = RefineOptions {
            seeds: 4,
            exact_seed: Some(7),
            steps: 20,
            impl_cmd: None,
            allow_self_model: true,
            inject_drift: Some(String::from("release")),
            lang: String::from("rust"),
        };
        let fail = run_refinement(&spec, "---", &fail_opts, &dir, &stub)?;
        assert!(!fail.passed);
        assert_eq!(fail.failing_seed, Some(7));
        assert_eq!(fail.minimal_actions, vec!["acquire", "release"]);
        assert!(fail.mermaid.contains("DRIFT: refinement_divergence"));
        assert!(fail.regression_test.contains("#[test]"));
        assert!(fail.format_text().contains("SEED=7"));
        assert!(fail.to_json().contains("\"failing_seed\":7"));

        let py_stub_opts = RefineOptions {
            seeds: 1,
            exact_seed: Some(1),
            steps: 6,
            impl_cmd: None,
            allow_self_model: true,
            inject_drift: Some(String::from("any")),
            lang: String::from("python"),
        };
        let py_r = run_refinement(&spec, "lock", &py_stub_opts, &dir, &stub)?;
        assert!(!py_r.passed);
        assert!(
            py_r.regression_test
                .contains("def test_refine_counterexample_lock")
        );
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn refine_external_oracle_and_edge_cases() -> TestResult {
        let dir = temp_dir("refine-ext");
        let spec = parse_toml_spec(LOCK_SPEC, 500)?;
        let stub = StubExec {
            code: 0,
            out: String::new(),
            err: String::new(),
        };
        let ext_ok = StubExec {
            code: 0,
            out: String::from("{\"states\":[{\"locked\":false,\"count\":0,\"mode\":\"idle\"}]}"),
            err: String::new(),
        };
        let short_opts = RefineOptions {
            seeds: 1,
            exact_seed: Some(1),
            steps: 2,
            impl_cmd: Some(String::from("oracle {input}")),
            allow_self_model: false,
            inject_drift: None,
            lang: String::from("python"),
        };
        assert!(!run_refinement(&spec, "lock", &short_opts, &dir, &ext_ok)?.passed);

        let bad_oracle = StubExec {
            code: 1,
            out: String::new(),
            err: String::from("boom"),
        };
        let ext_err_opts = RefineOptions {
            impl_cmd: Some(String::from("oracle")),
            ..short_opts.clone()
        };
        assert!(run_refinement(&spec, "lock", &ext_err_opts, &dir, &bad_oracle).is_err());

        for bad_out in ["{bad", "{}", "[1]"] {
            let ex = StubExec {
                code: 0,
                out: String::from(bad_out),
                err: String::new(),
            };
            assert!(run_refinement(&spec, "lock", &short_opts, &dir, &ex).is_err());
        }

        let zero_seeds = RefineOptions {
            seeds: 0,
            exact_seed: None,
            steps: 2,
            impl_cmd: None,
            allow_self_model: true,
            inject_drift: None,
            lang: String::from("python"),
        };
        assert!(run_refinement(&spec, "lock", &zero_seeds, &dir, &stub).is_err());

        let no_act_raw = "[init]\nx = \"a\"\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n";
        let no_act = parse_toml_spec(no_act_raw, 10)?;
        let empty_opts = RefineOptions {
            seeds: 1,
            exact_seed: None,
            steps: 3,
            impl_cmd: None,
            allow_self_model: true,
            inject_drift: None,
            lang: String::from("python"),
        };
        assert!(run_refinement(&no_act, "empty", &empty_opts, &dir, &stub)?.passed);

        let chain_raw = "[init]\nx = 0\n\
             [[action]]\nname = \"s1\"\nguard = \"x == 0\"\nupdates = [\"x = 1\"]\n\
             [[action]]\nname = \"s2\"\nguard = \"x == 1\"\nupdates = [\"x = 2\"]\n\
             [[action]]\nname = \"s3\"\nguard = \"x == 2\"\nupdates = [\"x = 3\"]\n\
             [[action]]\nname = \"s4\"\nguard = \"x == 3\"\nupdates = [\"x = 4\"]\n\
             [[invariant]]\nname = \"ok\"\nexpr = \"x <= 4\"\n";
        let chain_spec = parse_toml_spec(chain_raw, 10)?;
        let chain_opts = RefineOptions {
            seeds: 1,
            exact_seed: Some(1),
            steps: 4,
            impl_cmd: None,
            allow_self_model: true,
            inject_drift: Some(String::from("s4")),
            lang: String::from("python"),
        };
        let chain_res = run_refinement(&chain_spec, "chain", &chain_opts, &dir, &stub)?;
        assert_eq!(chain_res.minimal_actions, vec!["s1", "s2", "s3", "s4"]);

        let mut empty_state = BTreeMap::new();
        corrupt_state_value(&mut empty_state);
        assert!(empty_state.is_empty());
        let mut str_state =
            BTreeMap::from([(String::from("s"), ExprValue::Str(String::from("v")))]);
        corrupt_state_value(&mut str_state);
        assert_eq!(
            str_state.get("s"),
            Some(&ExprValue::Str(String::from("v_drift")))
        );
        let mut bool_state = BTreeMap::from([(String::from("b"), ExprValue::Bool(false))]);
        corrupt_state_value(&mut bool_state);
        assert_eq!(bool_state.get("b"), Some(&ExprValue::Bool(true)));
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn rational_arithmetic_parsing_and_reduction() -> TestResult {
        assert_eq!(Rational::parse("1000/3")?.to_string(), "1000/3");
        assert_eq!(Rational::parse("-10.25")?.to_string(), "-41/4");
        assert_eq!(Rational::parse("42")?.to_string(), "42");
        assert_eq!(Rational::new(2, -4).to_string(), "-1/2");
        let huge_frac = format!("1.{}", "9".repeat(40));
        let overflow_whole = format!("{}.1", "9".repeat(38));
        for bad_r in [
            "a/2",
            "1/b",
            "1/0",
            "1.",
            "a.5",
            "1.a",
            "nope",
            &huge_frac,
            &overflow_whole,
        ] {
            assert!(Rational::parse(bad_r).is_err());
        }
        Ok(())
    }

    #[test]
    fn conservation_verifies_exact_arithmetic_double_entry_nonces_and_supply() -> TestResult {
        let clean_toml = "\
[accounts]
alice = { balance = 5000, non_negative = true, nonce = 0 }
bob = 1000

[[tx]]
id = \"tx-1\"
account = \"alice\"
nonce = 1
expected_exact = 2500
booked_minor_units = 2500
entries = [
  { account = \"alice\", delta = -2500 },
  { account = \"bob\", delta = 2500 },
]
";
        let ok = check_conservation(clean_toml, false, None)?;
        assert!(ok.passed);
        assert_eq!(ok.total_supply, 6000);
        assert!(ok.to_json().contains("\"passed\":true"));
        assert!(ok.format_text().contains("conservation: pass"));
        assert!(check_conservation("[accounts]\nalice = 10\n", false, None)?.passed);

        let leak_toml = "\
[accounts]
alice = { balance = 5000, non_negative = true }
bob = { balance = 0, non_negative = true }

[[tx]]
id = \"tx-leak\"
expected_exact = \"1000/3\"
booked_minor_units = 333
entries = [
  { account = \"alice\", delta = -333 },
  { account = \"bob\", delta = 333 },
]
";
        let leak = check_conservation(leak_toml, false, None)?;
        assert_eq!(leak.violation_kind.as_deref(), Some("conservation-leak"));
        assert_eq!(leak.drift.as_deref(), Some("1/3"));
        assert!(leak.format_text().contains("tx=tx-leak"));
        assert!(leak.to_json().contains("conservation-leak"));

        let nonce_bad = "\
[accounts]
alice = 5000
[[tx]]
id = \"tx-skip\"
account = \"alice\"
nonce = 3
entries = [{ account = \"alice\", delta = -10 }, { account = \"bob\", delta = 10 }]
";
        assert_eq!(
            check_conservation(nonce_bad, false, None)?
                .violation_kind
                .as_deref(),
            Some("nonce_violation")
        );

        let imbalance = "\
[accounts]
alice = 5000
[[tx]]
id = \"tx-unbal\"
entries = [{ account = \"alice\", delta = -100 }, { account = \"bob\", delta = 90 }]
";
        assert_eq!(
            check_conservation(imbalance, false, None)?
                .violation_kind
                .as_deref(),
            Some("double_entry_imbalance")
        );

        let unauth_mint = "\
[accounts]
alice = 0
[[tx]]
id = \"tx-mint\"
kind = \"mint\"
entries = [{ account = \"alice\", delta = 100 }]
";
        assert_eq!(
            check_conservation(unauth_mint, false, None)?
                .violation_kind
                .as_deref(),
            Some("unauthorized_supply_change")
        );
        let auth_mint = format!("allow_mint_burn = true\n{unauth_mint}");
        let minted = check_conservation(&auth_mint, false, None)?;
        assert!(minted.passed && minted.total_supply == 100);
        Ok(())
    }

    #[test]
    fn conservation_jsonl_floats_and_error_paths() -> TestResult {
        let clean_toml = "\
[accounts]
alice = { balance = 5000, non_negative = true, nonce = 0 }
bob = 1000
[[tx]]
id = \"tx-1\"
entries = [{ account = \"alice\", delta = -2500 }, { account = \"bob\", delta = 2500 }]
";
        let neg_bal = "\
[accounts]
alice = { balance = 50, non_negative = true }
bob = 0
[[tx]]
id = \"tx-neg\"
entries = [{ account = \"alice\", delta = -100 }, { account = \"bob\", delta = 100 }]
";
        assert_eq!(
            check_conservation(neg_bal, false, None)?
                .violation_kind
                .as_deref(),
            Some("negative_balance")
        );

        for float_toml in [
            "[accounts]\nalice = 10\n[[tx]]\nid = \"f1\"\nexpected_exact = 1.5\nentries = []\n",
            "[accounts]\nalice = 10\n[[tx]]\nid = \"f2\"\nbooked_minor_units = 1.5\nentries = []\n",
            "[accounts]\nalice = 10\n[[tx]]\nid = \"f3\"\nentries = [{ account = \"alice\", delta = 1.5 }]\n",
        ] {
            assert_eq!(
                check_conservation(float_toml, false, None)?
                    .violation_kind
                    .as_deref(),
                Some("conservation-leak")
            );
        }

        let jsonl_ledger = "\
{\"type\":\"init\"}\n\
{\"type\":\"init\",\"allow_mint_burn\":true,\"accounts\":{\"alice\":{\"balance\":100,\"non_negative\":true,\"nonce\":0},\"bob\":50}}\n\n\
{\"id\":\"j1\",\"account\":\"alice\",\"nonce\":1,\"expected_exact\":\"50\",\"booked_minor_units\":\"50\",\"entries\":[{\"account\":\"alice\",\"delta\":-50},{\"account\":\"bob\",\"delta\":50}]}\n\
{\"id\":\"j2\",\"kind\":\"burn\",\"expected_exact\":-10,\"entries\":[{\"account\":\"bob\",\"delta\":-10}]}\n";
        let jrep = check_conservation(jsonl_ledger, true, None)?;
        assert!(!jrep.passed);
        assert_eq!(jrep.violation_kind.as_deref(), Some("conservation-leak"));

        let extra_tx = "{\"expected_exact\":10,\"booked_minor_units\":10,\"entries\":[{\"account\":\"alice\",\"delta\":-10},{\"account\":\"bob\",\"delta\":10}]}\n\
            {\"expected_exact\":5,\"entries\":[{\"account\":\"alice\",\"delta\":-5},{\"account\":\"bob\",\"delta\":5}]}\n";
        let combined = check_conservation(clean_toml, false, Some(extra_tx))?;
        assert!(combined.passed && combined.transactions_checked == 3);

        for float_jsonl in [
            "{\"expected_exact\":1.5,\"entries\":[]}",
            "{\"booked_minor_units\":1.5,\"entries\":[]}",
            "{\"entries\":[{\"account\":\"a\",\"delta\":1.5}]}",
        ] {
            assert_eq!(
                check_conservation(float_jsonl, true, None)?
                    .violation_kind
                    .as_deref(),
                Some("conservation-leak")
            );
        }

        for bad_toml in [
            "not = [",
            "[accounts]\na = { non_negative = true }\n",
            "[accounts]\na = { balance = 1.5 }\n",
            "[accounts]\na = 1.5\n",
            "[accounts]\na = \"bad\"\n",
            "[accounts]\na = true\n",
            "tx = [1]\n",
            "[[tx]]\nid = \"t\"\n",
            "[[tx]]\nentries = [1]\n",
            "[[tx]]\nentries = [{ delta = 1 }]\n",
            "[[tx]]\nentries = [{ account = \"a\" }]\n",
        ] {
            assert!(check_conservation(bad_toml, false, None).is_err());
        }
        for bad_jsonl in [
            "{bad",
            "{\"type\":\"init\",\"accounts\":{\"a\":1.5}}",
            "{\"type\":\"init\",\"accounts\":{\"a\":true}}",
            "{\"id\":\"t\"}",
            "{\"entries\":[{\"delta\":1}]}",
            "{\"entries\":[{\"account\":\"a\"}]}",
            "{\"entries\":[{\"account\":\"a\",\"delta\":\"bad\"}]}",
            "{\"entries\":[{\"account\":\"a\",\"delta\":true}]}",
        ] {
            assert!(check_conservation(bad_jsonl, true, None).is_err());
        }

        for err in [
            FormalDeepError::InvalidSpec(String::from("a")),
            FormalDeepError::InvalidTrace(String::from("b")),
            FormalDeepError::InvalidPolicy(String::from("c")),
            FormalDeepError::InvalidLedger(String::from("d")),
            FormalDeepError::Io(String::from("e")),
        ] {
            assert_ne!(err.to_string(), "");
        }
        Ok(())
    }
}
