use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dst::{SeededRng, TraceStep};
use crate::formal::{
    ActionSpec, ExprValue, FormalError, ProofVerdict, StateMachineSpec, UnknownReason, eval_expr,
    parse_tla_spec, parse_toml_spec,
};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};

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

fn expr_as_bool(val: &ExprValue, ctx: &str) -> Result<bool, FormalDeepError> {
    match val {
        ExprValue::Bool(b) => Ok(*b),
        _ => Err(FormalDeepError::InvalidSpec(format!(
            "{ctx}: expected boolean, got {}",
            val.display_str()
        ))),
    }
}

fn expr_as_int(val: &ExprValue, ctx: &str) -> Result<i64, FormalDeepError> {
    match val {
        ExprValue::Int(n) => Ok(*n),
        _ => Err(FormalDeepError::InvalidPolicy(format!(
            "{ctx}: expected integer, got {}",
            val.display_str()
        ))),
    }
}

fn state_to_strings(state: &BTreeMap<String, ExprValue>) -> BTreeMap<String, String> {
    state
        .iter()
        .map(|(k, v)| (k.clone(), v.display_str()))
        .collect()
}

fn format_state_label(state: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::with_capacity(state.len());
    for (k, v) in state {
        parts.push(format!("{k}={v}"));
    }
    parts.join(", ")
}

fn json_state_obj(state: &BTreeMap<String, String>) -> JsonValue {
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

fn json_to_expr_value(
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

fn states_match_vars(
    expected: &BTreeMap<String, ExprValue>,
    observed: &BTreeMap<String, ExprValue>,
    vars: &BTreeMap<String, ExprValue>,
) -> bool {
    vars.keys().all(|k| expected.get(k) == observed.get(k))
}

fn apply_action(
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum PolTok {
    Int(i64),
    Bool(bool),
    Str(String),
    Ident(String),
    LParen,
    RParen,
    Iff,
    Implies,
    Or,
    And,
    Not,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
}

fn tokenize_policy_expr(input: &str) -> Result<Vec<PolTok>, FormalDeepError> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes.get(i..i + 3) == Some(b"<=>") {
            out.push(PolTok::Iff);
            i += 3;
        } else if bytes.get(i..i + 2) == Some(b"=>") {
            out.push(PolTok::Implies);
            i += 2;
        } else if matches!(bytes.get(i..i + 2), Some(b"||" | b"\\/")) {
            out.push(PolTok::Or);
            i += 2;
        } else if matches!(bytes.get(i..i + 2), Some(b"&&" | b"/\\")) {
            out.push(PolTok::And);
            i += 2;
        } else if bytes.get(i..i + 2) == Some(b"==") {
            out.push(PolTok::Eq);
            i += 2;
        } else if matches!(bytes.get(i..i + 2), Some(b"!=" | b"/=")) {
            out.push(PolTok::Ne);
            i += 2;
        } else if bytes.get(i..i + 2) == Some(b"<=") {
            out.push(PolTok::Le);
            i += 2;
        } else if bytes.get(i..i + 2) == Some(b">=") {
            out.push(PolTok::Ge);
            i += 2;
        } else if let Some(tok) = match ch {
            b'(' => Some(PolTok::LParen),
            b')' => Some(PolTok::RParen),
            b'!' | b'~' => Some(PolTok::Not),
            b'=' => Some(PolTok::Eq),
            b'<' => Some(PolTok::Lt),
            b'>' => Some(PolTok::Gt),
            b'+' => Some(PolTok::Plus),
            b'-' => Some(PolTok::Minus),
            b'*' => Some(PolTok::Star),
            b'/' => Some(PolTok::Slash),
            b'%' => Some(PolTok::Percent),
            _ => None,
        } {
            out.push(tok);
            i += 1;
        } else if ch == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(FormalDeepError::InvalidPolicy(String::from(
                    "unterminated string literal",
                )));
            }
            out.push(PolTok::Str(input[start..i].to_owned()));
            i += 1;
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num: i64 = input[start..i].parse().map_err(|_| {
                FormalDeepError::InvalidPolicy(String::from("integer overflow in policy expr"))
            })?;
            out.push(PolTok::Int(num));
        } else if ch.is_ascii_alphabetic() || ch == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            match &input[start..i] {
                "true" | "TRUE" => out.push(PolTok::Bool(true)),
                "false" | "FALSE" => out.push(PolTok::Bool(false)),
                "and" => out.push(PolTok::And),
                "or" => out.push(PolTok::Or),
                "not" => out.push(PolTok::Not),
                word => out.push(PolTok::Ident(word.to_owned())),
            }
        } else {
            return Err(FormalDeepError::InvalidPolicy(format!(
                "unexpected character '{}' in policy expr",
                ch as char
            )));
        }
    }
    if out.is_empty() {
        return Err(FormalDeepError::InvalidPolicy(String::from(
            "empty policy expression",
        )));
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Iff,
    Implies,
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyExpr {
    Lit(ExprValue),
    Var(String),
    Not(Box<Self>),
    Neg(Box<Self>),
    Bin(BinOp, Box<Self>, Box<Self>),
}

struct PolParser<'a> {
    tokens: &'a [PolTok],
    pos: usize,
}

impl PolParser<'_> {
    fn peek(&self) -> Option<&PolTok> {
        self.tokens.get(self.pos)
    }

    fn parse_iff(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let mut left = self.parse_implies()?;
        while self.peek() == Some(&PolTok::Iff) {
            self.pos += 1;
            let right = self.parse_implies()?;
            left = PolicyExpr::Bin(BinOp::Iff, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_implies(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let left = self.parse_or()?;
        if self.peek() == Some(&PolTok::Implies) {
            self.pos += 1;
            let right = self.parse_implies()?;
            return Ok(PolicyExpr::Bin(
                BinOp::Implies,
                Box::new(left),
                Box::new(right),
            ));
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let mut left = self.parse_and()?;
        while self.peek() == Some(&PolTok::Or) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = PolicyExpr::Bin(BinOp::Or, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let mut left = self.parse_cmp()?;
        while self.peek() == Some(&PolTok::And) {
            self.pos += 1;
            let right = self.parse_cmp()?;
            left = PolicyExpr::Bin(BinOp::And, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let left = self.parse_add()?;
        let op = match self.peek() {
            Some(PolTok::Eq) => BinOp::Eq,
            Some(PolTok::Ne) => BinOp::Ne,
            Some(PolTok::Lt) => BinOp::Lt,
            Some(PolTok::Le) => BinOp::Le,
            Some(PolTok::Gt) => BinOp::Gt,
            Some(PolTok::Ge) => BinOp::Ge,
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.parse_add()?;
        Ok(PolicyExpr::Bin(op, Box::new(left), Box::new(right)))
    }

    fn parse_add(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let mut left = self.parse_mul()?;
        while let Some(op) = match self.peek() {
            Some(PolTok::Plus) => Some(BinOp::Add),
            Some(PolTok::Minus) => Some(BinOp::Sub),
            _ => None,
        } {
            self.pos += 1;
            let right = self.parse_mul()?;
            left = PolicyExpr::Bin(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        let mut left = self.parse_unary()?;
        while let Some(op) = match self.peek() {
            Some(PolTok::Star) => Some(BinOp::Mul),
            Some(PolTok::Slash) => Some(BinOp::Div),
            Some(PolTok::Percent) => Some(BinOp::Mod),
            _ => None,
        } {
            self.pos += 1;
            let right = self.parse_unary()?;
            left = PolicyExpr::Bin(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        match self.peek() {
            Some(PolTok::Not) => {
                self.pos += 1;
                Ok(PolicyExpr::Not(Box::new(self.parse_unary()?)))
            }
            Some(PolTok::Minus) => {
                self.pos += 1;
                Ok(PolicyExpr::Neg(Box::new(self.parse_unary()?)))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<PolicyExpr, FormalDeepError> {
        match self.peek().cloned() {
            Some(PolTok::Int(n)) => {
                self.pos += 1;
                Ok(PolicyExpr::Lit(ExprValue::Int(n)))
            }
            Some(PolTok::Bool(b)) => {
                self.pos += 1;
                Ok(PolicyExpr::Lit(ExprValue::Bool(b)))
            }
            Some(PolTok::Str(s)) => {
                self.pos += 1;
                Ok(PolicyExpr::Lit(ExprValue::Str(s)))
            }
            Some(PolTok::Ident(name)) => {
                self.pos += 1;
                Ok(PolicyExpr::Var(name))
            }
            Some(PolTok::LParen) => {
                self.pos += 1;
                let inner = self.parse_iff()?;
                if self.peek() != Some(&PolTok::RParen) {
                    return Err(FormalDeepError::InvalidPolicy(String::from(
                        "missing closing ')'",
                    )));
                }
                self.pos += 1;
                Ok(inner)
            }
            _ => Err(FormalDeepError::InvalidPolicy(String::from(
                "unexpected token in policy expression",
            ))),
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_policy_expr(input: &str) -> Result<PolicyExpr, FormalDeepError> {
    let tokens = tokenize_policy_expr(input)?;
    let mut parser = PolParser {
        tokens: &tokens,
        pos: 0,
    };
    let expr = parser.parse_iff()?;
    if parser.pos != tokens.len() {
        return Err(FormalDeepError::InvalidPolicy(format!(
            "trailing tokens in policy expr '{input}'"
        )));
    }
    Ok(expr)
}

fn eval_policy_bool(val: &ExprValue) -> Result<bool, FormalDeepError> {
    match val {
        ExprValue::Bool(b) => Ok(*b),
        _ => Err(FormalDeepError::InvalidPolicy(format!(
            "expected boolean, got {}",
            val.display_str()
        ))),
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn eval_policy_expr(
    expr: &PolicyExpr,
    env: &BTreeMap<String, ExprValue>,
) -> Result<ExprValue, FormalDeepError> {
    match expr {
        PolicyExpr::Lit(v) => Ok(v.clone()),
        PolicyExpr::Var(name) => env.get(name).cloned().ok_or_else(|| {
            FormalDeepError::InvalidPolicy(format!("unknown policy attribute '{name}'"))
        }),
        PolicyExpr::Not(inner) => Ok(ExprValue::Bool(!eval_policy_bool(&eval_policy_expr(
            inner, env,
        )?)?)),
        PolicyExpr::Neg(inner) => Ok(ExprValue::Int(-expr_as_int(
            &eval_policy_expr(inner, env)?,
            "unary minus",
        )?)),
        PolicyExpr::Bin(op, lhs, rhs) => {
            let lv = eval_policy_expr(lhs, env)?;
            let rv = eval_policy_expr(rhs, env)?;
            match op {
                BinOp::Iff => Ok(ExprValue::Bool(
                    eval_policy_bool(&lv)? == eval_policy_bool(&rv)?,
                )),
                BinOp::Implies => Ok(ExprValue::Bool(
                    !eval_policy_bool(&lv)? || eval_policy_bool(&rv)?,
                )),
                BinOp::Or => Ok(ExprValue::Bool(
                    eval_policy_bool(&lv)? || eval_policy_bool(&rv)?,
                )),
                BinOp::And => Ok(ExprValue::Bool(
                    eval_policy_bool(&lv)? && eval_policy_bool(&rv)?,
                )),
                BinOp::Eq => Ok(ExprValue::Bool(lv == rv)),
                BinOp::Ne => Ok(ExprValue::Bool(lv != rv)),
                BinOp::Lt => Ok(ExprValue::Bool(
                    expr_as_int(&lv, "<")? < expr_as_int(&rv, "<")?,
                )),
                BinOp::Le => Ok(ExprValue::Bool(
                    expr_as_int(&lv, "<=")? <= expr_as_int(&rv, "<=")?,
                )),
                BinOp::Gt => Ok(ExprValue::Bool(
                    expr_as_int(&lv, ">")? > expr_as_int(&rv, ">")?,
                )),
                BinOp::Ge => Ok(ExprValue::Bool(
                    expr_as_int(&lv, ">=")? >= expr_as_int(&rv, ">=")?,
                )),
                BinOp::Add => Ok(ExprValue::Int(
                    expr_as_int(&lv, "+")?.saturating_add(expr_as_int(&rv, "+")?),
                )),
                BinOp::Sub => Ok(ExprValue::Int(
                    expr_as_int(&lv, "-")?.saturating_sub(expr_as_int(&rv, "-")?),
                )),
                BinOp::Mul => Ok(ExprValue::Int(
                    expr_as_int(&lv, "*")?.saturating_mul(expr_as_int(&rv, "*")?),
                )),
                BinOp::Div => {
                    let b = expr_as_int(&rv, "/")?;
                    if b == 0 {
                        return Err(FormalDeepError::InvalidPolicy(String::from(
                            "division by zero",
                        )));
                    }
                    Ok(ExprValue::Int(expr_as_int(&lv, "/")? / b))
                }
                BinOp::Mod => {
                    let b = expr_as_int(&rv, "%")?;
                    if b == 0 {
                        return Err(FormalDeepError::InvalidPolicy(String::from(
                            "modulo by zero",
                        )));
                    }
                    Ok(ExprValue::Int(expr_as_int(&lv, "%")? % b))
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRule {
    pub name: String,
    pub allow: bool,
    pub when_raw: String,
    pub when: PolicyExpr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyProperty {
    pub name: String,
    pub expr_raw: String,
    pub expr: PolicyExpr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicySpec {
    pub default_allow: bool,
    pub domains: BTreeMap<String, Vec<ExprValue>>,
    pub rules: Vec<PolicyRule>,
    pub properties: Vec<PolicyProperty>,
}

fn toml_domain_val(val: &TomlValue) -> Result<ExprValue, FormalDeepError> {
    match val {
        TomlValue::Bool(b) => Ok(ExprValue::Bool(*b)),
        TomlValue::Int(n) => Ok(ExprValue::Int(*n)),
        TomlValue::Str(s) => Ok(ExprValue::Str(s.clone())),
        _ => Err(FormalDeepError::InvalidPolicy(String::from(
            "domain values must be bool, int, or string",
        ))),
    }
}

fn parse_policy_effect(raw: &str, ctx: &str) -> Result<bool, FormalDeepError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow" => Ok(true),
        "deny" => Ok(false),
        other => Err(FormalDeepError::InvalidPolicy(format!(
            "{ctx}: expected 'allow' or 'deny', got '{other}'"
        ))),
    }
}

fn parse_policy_rules(
    parsed: &BTreeMap<String, TomlValue>,
) -> Result<Vec<PolicyRule>, FormalDeepError> {
    let mut rules = Vec::new();
    let Some(raw_rules) = parsed.get("rule").and_then(TomlValue::as_array) else {
        return Ok(rules);
    };
    for (idx, item) in raw_rules.iter().enumerate() {
        let Some(tbl) = item.as_table() else {
            return Err(FormalDeepError::InvalidPolicy(String::from(
                "[[rule]] must be a table",
            )));
        };
        let name = tbl
            .get("name")
            .and_then(TomlValue::as_str)
            .map_or_else(|| format!("rule_{idx}"), str::to_owned);
        let effect_raw = tbl
            .get("effect")
            .and_then(TomlValue::as_str)
            .unwrap_or("allow");
        let allow = parse_policy_effect(effect_raw, &name)?;
        let when_raw = tbl
            .get("when")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .trim();
        if when_raw.is_empty() {
            return Err(FormalDeepError::InvalidPolicy(format!(
                "rule '{name}' missing 'when' predicate"
            )));
        }
        let when = parse_policy_expr(when_raw)?;
        rules.push(PolicyRule {
            name,
            allow,
            when_raw: when_raw.to_owned(),
            when,
        });
    }
    Ok(rules)
}

fn parse_policy_properties(
    parsed: &BTreeMap<String, TomlValue>,
) -> Result<Vec<PolicyProperty>, FormalDeepError> {
    let mut properties = Vec::new();
    let Some(raw_props) = parsed.get("property").and_then(TomlValue::as_array) else {
        return Ok(properties);
    };
    for item in raw_props {
        let Some(tbl) = item.as_table() else {
            return Err(FormalDeepError::InvalidPolicy(String::from(
                "[[property]] must be a table",
            )));
        };
        let name = tbl
            .get("name")
            .and_then(TomlValue::as_str)
            .unwrap_or("property")
            .to_owned();
        let expr_raw = tbl
            .get("expr")
            .and_then(TomlValue::as_str)
            .unwrap_or("")
            .trim();
        if expr_raw.is_empty() {
            return Err(FormalDeepError::InvalidPolicy(format!(
                "property '{name}' missing 'expr'"
            )));
        }
        let expr = parse_policy_expr(expr_raw)?;
        properties.push(PolicyProperty {
            name,
            expr_raw: expr_raw.to_owned(),
            expr,
        });
    }
    Ok(properties)
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_policy_spec(text: &str) -> Result<PolicySpec, FormalDeepError> {
    let parsed = parse_toml(text).map_err(|e| FormalDeepError::InvalidPolicy(e.to_string()))?;
    let default_raw = parsed
        .get("default")
        .and_then(TomlValue::as_str)
        .unwrap_or("deny");
    let default_allow = parse_policy_effect(default_raw, "default")?;
    let Some(dom_tbl) = parsed.get("domains").and_then(TomlValue::as_table) else {
        return Err(FormalDeepError::InvalidPolicy(String::from(
            "policy missing [domains] table",
        )));
    };
    if dom_tbl.is_empty() {
        return Err(FormalDeepError::InvalidPolicy(String::from(
            "[domains] must declare at least one attribute",
        )));
    }
    let mut domains = BTreeMap::new();
    for (k, v) in dom_tbl {
        let Some(arr) = v.as_array() else {
            return Err(FormalDeepError::InvalidPolicy(format!(
                "domain '{k}' must be an array"
            )));
        };
        if arr.is_empty() {
            return Err(FormalDeepError::InvalidPolicy(format!(
                "domain '{k}' must not be empty"
            )));
        }
        let mut vals = Vec::with_capacity(arr.len());
        for item in arr {
            vals.push(toml_domain_val(item)?);
        }
        domains.insert(k.clone(), vals);
    }
    let rules = parse_policy_rules(&parsed)?;
    let properties = parse_policy_properties(&parsed)?;
    Ok(PolicySpec {
        default_allow,
        domains,
        rules,
        properties,
    })
}

fn eval_policy_decision(
    spec: &PolicySpec,
    env: &BTreeMap<String, ExprValue>,
) -> Result<bool, FormalDeepError> {
    for rule in &spec.rules {
        if eval_policy_bool(&eval_policy_expr(&rule.when, env)?)? {
            return Ok(rule.allow);
        }
    }
    Ok(spec.default_allow)
}

fn smt_ident(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

fn smt_enum_const(raw: &str) -> String {
    format!("str_{}", smt_ident(raw))
}

fn expr_to_smt(expr: &PolicyExpr) -> String {
    match expr {
        PolicyExpr::Lit(ExprValue::Bool(b)) => String::from(if *b { "true" } else { "false" }),
        PolicyExpr::Lit(ExprValue::Int(n)) => {
            if *n < 0 {
                format!("(- {})", n.unsigned_abs())
            } else {
                n.to_string()
            }
        }
        PolicyExpr::Lit(ExprValue::Str(s)) => smt_enum_const(s),
        PolicyExpr::Var(v) => smt_ident(v),
        PolicyExpr::Not(inner) => format!("(not {})", expr_to_smt(inner)),
        PolicyExpr::Neg(inner) => format!("(- {})", expr_to_smt(inner)),
        PolicyExpr::Bin(op, lhs, rhs) => {
            let l = expr_to_smt(lhs);
            let r = expr_to_smt(rhs);
            let sym = match op {
                BinOp::Iff | BinOp::Eq => "=",
                BinOp::Implies => "=>",
                BinOp::Or => "or",
                BinOp::And => "and",
                BinOp::Ne => "distinct",
                BinOp::Lt => "<",
                BinOp::Le => "<=",
                BinOp::Gt => ">",
                BinOp::Ge => ">=",
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "div",
                BinOp::Mod => "mod",
            };
            format!("({sym} {l} {r})")
        }
    }
}

fn smt_policy_ite(spec: &PolicySpec) -> String {
    let mut acc = String::from(if spec.default_allow { "true" } else { "false" });
    for rule in spec.rules.iter().rev() {
        let cond = expr_to_smt(&rule.when);
        let branch = if rule.allow { "true" } else { "false" };
        acc = format!("(ite {cond} {branch} {acc})");
    }
    acc
}

fn collect_str_lits(expr: &PolicyExpr, out: &mut Vec<String>) {
    match expr {
        PolicyExpr::Lit(ExprValue::Str(s)) => {
            if !out.contains(s) {
                out.push(s.clone());
            }
        }
        PolicyExpr::Not(inner) | PolicyExpr::Neg(inner) => collect_str_lits(inner, out),
        PolicyExpr::Bin(_, l, r) => {
            collect_str_lits(l, out);
            collect_str_lits(r, out);
        }
        PolicyExpr::Lit(_) | PolicyExpr::Var(_) => {}
    }
}

#[must_use]
pub fn render_smt_lib2(spec: &PolicySpec, compare: Option<&PolicySpec>) -> String {
    let mut has_int = false;
    let mut enum_vals: Vec<String> = Vec::new();
    for vals in spec.domains.values() {
        for v in vals {
            match v {
                ExprValue::Int(_) => has_int = true,
                ExprValue::Str(s) => {
                    if !enum_vals.contains(s) {
                        enum_vals.push(s.clone());
                    }
                }
                ExprValue::Bool(_) => {}
            }
        }
    }
    for rule in &spec.rules {
        collect_str_lits(&rule.when, &mut enum_vals);
    }
    for prop in &spec.properties {
        collect_str_lits(&prop.expr, &mut enum_vals);
    }
    if let Some(old) = compare {
        for rule in &old.rules {
            collect_str_lits(&rule.when, &mut enum_vals);
        }
    }

    let logic = if has_int { "QF_UFLIA" } else { "QF_UF" };
    let mut out = format!("(set-logic {logic})\n");
    if !enum_vals.is_empty() {
        out.push_str("(declare-sort EnumVal 0)\n");
        for v in &enum_vals {
            let _ = writeln!(out, "(declare-const {} EnumVal)", smt_enum_const(v));
        }
        if enum_vals.len() > 1 {
            let names: Vec<String> = enum_vals.iter().map(|v| smt_enum_const(v)).collect();
            let _ = writeln!(out, "(assert (distinct {}))", names.join(" "));
        }
    }

    for (name, vals) in &spec.domains {
        let ident = smt_ident(name);
        match &vals[0] {
            ExprValue::Bool(_) => {
                let _ = writeln!(out, "(declare-const {ident} Bool)");
            }
            ExprValue::Int(_) => {
                let _ = writeln!(out, "(declare-const {ident} Int)");
                let disj: Vec<String> = vals
                    .iter()
                    .map(|v| format!("(= {ident} {})", expr_to_smt(&PolicyExpr::Lit(v.clone()))))
                    .collect();
                let _ = writeln!(out, "(assert (or {}))", disj.join(" "));
            }
            ExprValue::Str(_) => {
                let _ = writeln!(out, "(declare-const {ident} EnumVal)");
                let disj: Vec<String> = vals
                    .iter()
                    .map(|v| format!("(= {ident} {})", expr_to_smt(&PolicyExpr::Lit(v.clone()))))
                    .collect();
                let _ = writeln!(out, "(assert (or {}))", disj.join(" "));
            }
        }
    }

    out.push_str("(declare-const allow Bool)\n");
    out.push_str("(declare-const deny Bool)\n");
    let _ = writeln!(out, "(assert (= allow {}))", smt_policy_ite(spec));
    out.push_str("(assert (= deny (not allow)))\n");

    let mut obligations: Vec<String> = spec
        .properties
        .iter()
        .map(|p| expr_to_smt(&p.expr))
        .collect();
    if let Some(old) = compare {
        out.push_str("(declare-const old_allow Bool)\n");
        let _ = writeln!(out, "(assert (= old_allow {}))", smt_policy_ite(old));
        obligations.push(String::from("(= old_allow allow)"));
    }
    match obligations.as_slice() {
        [] => {}
        [only] => {
            let _ = writeln!(out, "(assert (not {only}))");
        }
        many => {
            let _ = writeln!(out, "(assert (not (and {})))", many.join(" "));
        }
    }
    out.push_str("(check-sat)\n(get-model)\n");
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyViolation {
    pub property: String,
    pub assignment: BTreeMap<String, String>,
    pub decision: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyReport {
    pub passed: bool,
    pub combinations_checked: usize,
    pub properties_checked: usize,
    pub equivalence_checked: bool,
    pub violations: Vec<PolicyViolation>,
    pub smt_lib2: String,
    pub solver_output: Option<String>,
    pub detail: String,
}

impl PolicyReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let viols = self
            .violations
            .iter()
            .map(|v| {
                JsonValue::Object(vec![
                    (String::from("property"), JsonValue::Str(v.property.clone())),
                    (String::from("assignment"), json_state_obj(&v.assignment)),
                    (String::from("decision"), JsonValue::Str(v.decision.clone())),
                    (String::from("detail"), JsonValue::Str(v.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("combinations_checked"),
                JsonValue::U64(self.combinations_checked as u64),
            ),
            (
                String::from("properties_checked"),
                JsonValue::U64(self.properties_checked as u64),
            ),
            (
                String::from("equivalence_checked"),
                JsonValue::Bool(self.equivalence_checked),
            ),
            (String::from("violations"), JsonValue::Array(viols)),
            (
                String::from("solver_output"),
                self.solver_output
                    .as_ref()
                    .map_or(JsonValue::Null, |s| JsonValue::Str(s.clone())),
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
            "ratchet formal policy: {status} (combinations={}, properties={}, violations={})",
            self.combinations_checked,
            self.properties_checked,
            self.violations.len()
        );
        let _ = writeln!(out, "  detail: {}", self.detail);
        for v in &self.violations {
            let _ = writeln!(
                out,
                "  [FAIL] {}: {} -> {} ({})",
                v.property,
                format_state_label(&v.assignment),
                v.decision,
                v.detail
            );
        }
        out
    }
}

fn enumerate_domain_assignments(
    domains: &BTreeMap<String, Vec<ExprValue>>,
) -> Vec<BTreeMap<String, ExprValue>> {
    let mut combos = vec![BTreeMap::new()];
    for (key, values) in domains {
        let mut next = Vec::with_capacity(combos.len() * values.len());
        for base in &combos {
            for val in values {
                let mut cloned = base.clone();
                cloned.insert(key.clone(), val.clone());
                next.push(cloned);
            }
        }
        combos = next;
    }
    combos
}

fn unique_temp_file(prefix: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "ratchet-{prefix}-{}-{nanos}.{ext}",
        std::process::id()
    ))
}

fn run_external_smt_solver(
    cmd_raw: &str,
    smt_lib2: &str,
    smt_out: Option<&Path>,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> Result<(String, Option<PolicyViolation>), FormalDeepError> {
    let temp_path = if smt_out.is_some() {
        None
    } else {
        let p = unique_temp_file("policy", "smt2");
        fs::write(&p, smt_lib2)?;
        Some(p)
    };
    let target_path = smt_out.unwrap_or_else(|| temp_path.as_deref().unwrap_or(Path::new("")));
    let path_str = target_path.to_string_lossy();
    let command = if cmd_raw.contains("{smt}") {
        cmd_raw.replace("{smt}", &path_str)
    } else {
        format!("{cmd_raw} '{path_str}'")
    };
    let out = executor.run_shell(&command, cwd);
    if let Some(p) = temp_path {
        let _ = fs::remove_file(p);
    }
    let stdout_trimmed = out.stdout.trim().to_owned();
    let has_sat = stdout_trimmed.lines().any(|line| line.trim() == "sat");
    let viol = if out.exit_code != 0 || has_sat {
        Some(PolicyViolation {
            property: String::from("external_smt_solver"),
            assignment: BTreeMap::new(),
            decision: String::from(if has_sat { "SAT" } else { "ERROR" }),
            detail: format!(
                "external solver failed or found counterexample (exit={}): {}",
                out.exit_code, stdout_trimmed
            ),
        })
    } else {
        None
    };
    Ok((stdout_trimmed, viol))
}

#[allow(clippy::missing_errors_doc)]
pub fn verify_policy(
    spec: &PolicySpec,
    compare: Option<&PolicySpec>,
    solver_cmd: Option<&str>,
    smt_out: Option<&Path>,
    cwd: &Path,
    executor: &dyn CommandExecutor,
) -> Result<PolicyReport, FormalDeepError> {
    if spec.properties.is_empty() && compare.is_none() {
        return Err(FormalDeepError::InvalidPolicy(String::from(
            "policy must declare at least one [[property]] or provide --compare",
        )));
    }
    if let Some(old) = compare {
        let old_keys: Vec<&String> = old.domains.keys().collect();
        let new_keys: Vec<&String> = spec.domains.keys().collect();
        if old_keys != new_keys {
            return Err(FormalDeepError::InvalidPolicy(String::from(
                "compared policies must declare identical [domains] attributes",
            )));
        }
    }

    let smt_lib2 = render_smt_lib2(spec, compare);
    if let Some(dest) = smt_out {
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, &smt_lib2)?;
    }

    let combos = enumerate_domain_assignments(&spec.domains);
    let mut violations: Vec<PolicyViolation> = Vec::new();
    let mut seen_props = Vec::new();

    for combo in &combos {
        let allow = eval_policy_decision(spec, combo)?;
        let decision = if allow { "ALLOW" } else { "DENY" };
        let mut prop_env = combo.clone();
        prop_env.insert(String::from("allow"), ExprValue::Bool(allow));
        prop_env.insert(String::from("deny"), ExprValue::Bool(!allow));

        for prop in &spec.properties {
            if seen_props.contains(&prop.name) {
                continue;
            }
            if !eval_policy_bool(&eval_policy_expr(&prop.expr, &prop_env)?)? {
                seen_props.push(prop.name.clone());
                let assignment = state_to_strings(combo);
                violations.push(PolicyViolation {
                    property: prop.name.clone(),
                    assignment: assignment.clone(),
                    decision: String::from(decision),
                    detail: format!(
                        "policy-escalation-gap: {} -> {decision} violates '{}'",
                        format_state_label(&assignment),
                        prop.expr_raw
                    ),
                });
            }
        }

        if let Some(old) = compare
            && !seen_props.iter().any(|n| n == "refactor_equivalence")
        {
            let old_allow = eval_policy_decision(old, combo)?;
            if old_allow != allow {
                seen_props.push(String::from("refactor_equivalence"));
                let assignment = state_to_strings(combo);
                let old_dec = if old_allow { "ALLOW" } else { "DENY" };
                violations.push(PolicyViolation {
                    property: String::from("refactor_equivalence"),
                    assignment: assignment.clone(),
                    decision: String::from(decision),
                    detail: format!(
                        "policy drift: {} changed from {old_dec} to {decision}",
                        format_state_label(&assignment)
                    ),
                });
            }
        }
    }

    let mut solver_output = None;
    if let Some(cmd_raw) = solver_cmd.filter(|s| !s.trim().is_empty()) {
        let (out_str, maybe_viol) =
            run_external_smt_solver(cmd_raw, &smt_lib2, smt_out, cwd, executor)?;
        if let Some(v) = maybe_viol {
            violations.push(v);
        }
        solver_output = Some(out_str);
    }

    let passed = violations.is_empty();
    let detail = if passed {
        format!(
            "all {} property check(s) proved across all {} domain combinations",
            spec.properties.len() + usize::from(compare.is_some()),
            combos.len()
        )
    } else {
        violations[0].detail.clone()
    };

    Ok(PolicyReport {
        passed,
        combinations_checked: combos.len(),
        properties_checked: spec.properties.len(),
        equivalence_checked: compare.is_some(),
        violations,
        smt_lib2,
        solver_output,
        detail,
    })
}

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

fn corrupt_state_value(state: &mut BTreeMap<String, ExprValue>) {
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
