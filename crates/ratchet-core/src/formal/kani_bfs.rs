#[allow(clippy::wildcard_imports)]
use super::*;
use crate::dst::{
    DstOptions, ReachSiteSpec, TargetDstOptions, TraceStep, run_dst_suite, run_target_dst_campaign,
};
use crate::json::JsonValue;
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprValue {
    Int(i64),
    Bool(bool),
    Str(String),
}

impl ExprValue {
    #[must_use]
    pub fn display_str(&self) -> String {
        match self {
            Self::Int(n) => n.to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Str(s) => s.clone(),
        }
    }

    fn as_int(&self) -> Result<i64, FormalError> {
        match self {
            Self::Int(n) => Ok(*n),
            _ => Err(FormalError::InvalidExpr(format!(
                "expected integer, got {}",
                self.display_str()
            ))),
        }
    }

    fn as_bool(&self) -> Result<bool, FormalError> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(FormalError::InvalidExpr(format!(
                "expected boolean, got {}",
                self.display_str()
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Int(i64),
    Bool(bool),
    Str(String),
    Ident(String),
    LParen,
    RParen,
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

fn next_two_char_op(a: u8, b: Option<&u8>) -> Option<Token> {
    match (a, b) {
        (b'|', Some(b'|')) | (b'\\', Some(b'/')) => Some(Token::Or),
        (b'&', Some(b'&')) | (b'/', Some(b'\\')) => Some(Token::And),
        (b'/' | b'!', Some(b'=')) => Some(Token::Ne),
        (b'=', Some(b'=')) => Some(Token::Eq),
        (b'<', Some(b'=')) => Some(Token::Le),
        (b'>', Some(b'=')) => Some(Token::Ge),
        _ => None,
    }
}

fn next_single_char_op(ch: u8) -> Option<Token> {
    match ch {
        b'(' => Some(Token::LParen),
        b')' => Some(Token::RParen),
        b'+' => Some(Token::Plus),
        b'-' => Some(Token::Minus),
        b'*' => Some(Token::Star),
        b'/' => Some(Token::Slash),
        b'%' => Some(Token::Percent),
        b'~' | b'!' => Some(Token::Not),
        b'=' => Some(Token::Eq),
        b'<' => Some(Token::Lt),
        b'>' => Some(Token::Gt),
        _ => None,
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, FormalError> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some(tok) = next_two_char_op(ch, bytes.get(i + 1)) {
            out.push(tok);
            i += 2;
        } else if let Some(tok) = next_single_char_op(ch) {
            out.push(tok);
            i += 1;
        } else if ch == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(FormalError::InvalidExpr(String::from(
                    "unterminated string",
                )));
            }
            out.push(Token::Str(input[start..i].to_owned()));
            i += 1;
        } else if ch.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num: i64 = input[start..i]
                .parse()
                .map_err(|_| FormalError::InvalidExpr(String::from("integer overflow")))?;
            out.push(Token::Int(num));
        } else if ch.is_ascii_alphabetic() || ch == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &input[start..i];
            match word {
                "true" | "TRUE" => out.push(Token::Bool(true)),
                "false" | "FALSE" => out.push(Token::Bool(false)),
                "and" => out.push(Token::And),
                "or" => out.push(Token::Or),
                "not" => out.push(Token::Not),
                _ => out.push(Token::Ident(word.to_owned())),
            }
        } else {
            return Err(FormalError::InvalidExpr(format!(
                "unexpected character '{}'",
                ch as char
            )));
        }
    }
    Ok(out)
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    env: &'a BTreeMap<String, ExprValue>,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_or(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_and()?;
        while self.peek() == Some(&Token::Or) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = ExprValue::Bool(left.as_bool()? || right.as_bool()?);
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_cmp()?;
        while self.peek() == Some(&Token::And) {
            self.pos += 1;
            let right = self.parse_cmp()?;
            left = ExprValue::Bool(left.as_bool()? && right.as_bool()?);
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<ExprValue, FormalError> {
        let left = self.parse_add()?;
        let op = match self.peek() {
            Some(Token::Eq) => 0u8,
            Some(Token::Ne) => 1u8,
            Some(Token::Lt) => 2u8,
            Some(Token::Le) => 3u8,
            Some(Token::Gt) => 4u8,
            Some(Token::Ge) => 5u8,
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.parse_add()?;
        let res = match op {
            0 => left == right,
            1 => left != right,
            2 => left.as_int()? < right.as_int()?,
            3 => left.as_int()? <= right.as_int()?,
            4 => left.as_int()? > right.as_int()?,
            _ => left.as_int()? >= right.as_int()?,
        };
        Ok(ExprValue::Bool(res))
    }

    fn parse_add(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_mul()?;
        while matches!(self.peek(), Some(Token::Plus | Token::Minus)) {
            let is_add = self.peek() == Some(&Token::Plus);
            self.pos += 1;
            let right = self.parse_mul()?;
            let a = left.as_int()?;
            let b = right.as_int()?;
            left = ExprValue::Int(if is_add {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            });
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<ExprValue, FormalError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => 0u8,
                Some(Token::Slash) => 1u8,
                Some(Token::Percent) => 2u8,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_unary()?;
            let a = left.as_int()?;
            let b = right.as_int()?;
            let val = if op == 0 {
                a.saturating_mul(b)
            } else if op == 1 {
                if b == 0 {
                    return Err(FormalError::InvalidExpr(String::from("division by zero")));
                }
                a / b
            } else {
                if b == 0 {
                    return Err(FormalError::InvalidExpr(String::from("modulo by zero")));
                }
                a % b
            };
            left = ExprValue::Int(val);
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<ExprValue, FormalError> {
        match self.peek() {
            Some(Token::Not) => {
                self.pos += 1;
                let v = self.parse_unary()?;
                Ok(ExprValue::Bool(!v.as_bool()?))
            }
            Some(Token::Minus) => {
                self.pos += 1;
                let v = self.parse_unary()?;
                Ok(ExprValue::Int(-v.as_int()?))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<ExprValue, FormalError> {
        match self.peek().cloned() {
            Some(Token::Int(n)) => {
                self.pos += 1;
                Ok(ExprValue::Int(n))
            }
            Some(Token::Bool(b)) => {
                self.pos += 1;
                Ok(ExprValue::Bool(b))
            }
            Some(Token::Str(s)) => {
                self.pos += 1;
                Ok(ExprValue::Str(s))
            }
            Some(Token::Ident(name)) => {
                self.pos += 1;
                self.env.get(&name).cloned().ok_or_else(|| {
                    FormalError::InvalidExpr(format!("unknown state variable '{name}'"))
                })
            }
            Some(Token::LParen) => {
                self.pos += 1;
                let inner = self.parse_or()?;
                if self.peek() != Some(&Token::RParen) {
                    return Err(FormalError::InvalidExpr(String::from(
                        "missing closing ')'",
                    )));
                }
                self.pos += 1;
                Ok(inner)
            }
            _ => Err(FormalError::InvalidExpr(String::from(
                "unexpected end of expression",
            ))),
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn eval_expr(expr: &str, env: &BTreeMap<String, ExprValue>) -> Result<ExprValue, FormalError> {
    let tokens = tokenize(expr)?;
    if tokens.is_empty() {
        return Err(FormalError::InvalidExpr(String::from("empty expression")));
    }
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        env,
    };
    let value = parser.parse_or()?;
    if parser.pos != tokens.len() {
        return Err(FormalError::InvalidExpr(format!(
            "trailing tokens in '{expr}'"
        )));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionSpec {
    pub name: String,
    pub guard: String,
    pub updates: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantSpec {
    pub name: String,
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateMachineSpec {
    pub max_states: usize,
    pub init: BTreeMap<String, ExprValue>,
    pub actions: Vec<ActionSpec>,
    pub invariants: Vec<InvariantSpec>,
}

fn parse_update_assignment(raw: &str) -> Result<(String, String), FormalError> {
    let Some((lhs, rhs)) = raw.split_once('=') else {
        return Err(FormalError::InvalidSpec(format!(
            "update '{raw}' must be 'var = expr'"
        )));
    };
    let var = lhs.trim().trim_end_matches('\'').trim();
    let expr = rhs.trim();
    if var.is_empty() || expr.is_empty() {
        return Err(FormalError::InvalidSpec(format!(
            "malformed update '{raw}'"
        )));
    }
    Ok((var.to_owned(), expr.to_owned()))
}

fn toml_to_expr_value(val: &TomlValue) -> Result<ExprValue, FormalError> {
    match val {
        TomlValue::Int(n) => Ok(ExprValue::Int(*n)),
        TomlValue::Bool(b) => Ok(ExprValue::Bool(*b)),
        TomlValue::Str(s) => Ok(ExprValue::Str(s.clone())),
        _ => Err(FormalError::InvalidSpec(String::from(
            "[init] values must be int, bool, or string",
        ))),
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_toml_spec(
    text: &str,
    default_max_states: usize,
) -> Result<StateMachineSpec, FormalError> {
    let parsed = parse_toml(text).map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
    let max_states = toml_opt_usize(&parsed, "max_states", default_max_states);
    let Some(init_tbl) = parsed.get("init").and_then(TomlValue::as_table) else {
        return Err(FormalError::InvalidSpec(String::from(
            "missing [init] table",
        )));
    };
    let mut init = BTreeMap::new();
    for (k, v) in init_tbl {
        init.insert(k.clone(), toml_to_expr_value(v)?);
    }
    let mut actions = Vec::new();
    if let Some(raw_actions) = parsed.get("action").and_then(TomlValue::as_array) {
        for item in raw_actions {
            let Some(tbl) = item.as_table() else {
                return Err(FormalError::InvalidSpec(String::from(
                    "[[action]] must be a table",
                )));
            };
            let name = toml_opt_str(tbl, "name", "");
            let guard = toml_opt_str(tbl, "guard", "true");
            let raw_updates = toml_string_list(tbl, "updates")
                .map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
            let mut updates = Vec::with_capacity(raw_updates.len());
            for u in raw_updates {
                updates.push(parse_update_assignment(&u)?);
            }
            actions.push(ActionSpec {
                name: if name.is_empty() {
                    String::from("step")
                } else {
                    name
                },
                guard,
                updates,
            });
        }
    }
    let mut invariants = Vec::new();
    if let Some(raw_invs) = parsed.get("invariant").and_then(TomlValue::as_array) {
        for item in raw_invs {
            let Some(tbl) = item.as_table() else {
                return Err(FormalError::InvalidSpec(String::from(
                    "[[invariant]] must be a table",
                )));
            };
            let name = toml_opt_str(tbl, "name", "invariant");
            let expr = toml_opt_str(tbl, "expr", "");
            if expr.trim().is_empty() {
                return Err(FormalError::InvalidSpec(format!(
                    "invariant '{name}' missing 'expr'"
                )));
            }
            invariants.push(InvariantSpec { name, expr });
        }
    }
    if invariants.is_empty() {
        return Err(FormalError::InvalidSpec(String::from(
            "spec must declare at least one [[invariant]]",
        )));
    }
    Ok(StateMachineSpec {
        max_states,
        init,
        actions,
        invariants,
    })
}

fn collect_tla_definitions(text: &str) -> BTreeMap<String, String> {
    let mut defs: BTreeMap<String, String> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("\\*")
            || trimmed.starts_with("----")
            || trimmed.starts_with("====")
            || trimmed.starts_with("EXTENDS ")
            || trimmed.starts_with("VARIABLES ")
            || trimmed.starts_with("VARIABLE ")
        {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once("==") {
            let name = lhs.trim().to_owned();
            defs.insert(name.clone(), rhs.trim().to_owned());
            current = Some(name);
        } else if let Some(active) = &current
            && let Some(body) = defs.get_mut(active)
        {
            body.push(' ');
            body.push_str(trimmed);
        }
    }
    defs
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_tla_spec(text: &str, max_states: usize) -> Result<StateMachineSpec, FormalError> {
    let defs = collect_tla_definitions(text);
    let Some(init_body) = defs.get("Init") else {
        return Err(FormalError::InvalidSpec(String::from(
            "TLA spec missing 'Init =='",
        )));
    };
    let mut init = BTreeMap::new();
    let empty_env = BTreeMap::new();
    for clause in init_body.split("/\\") {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (var, rhs) = parse_update_assignment(trimmed)?;
        init.insert(var, eval_expr(&rhs, &empty_env)?);
    }
    let Some(next_body) = defs.get("Next") else {
        return Err(FormalError::InvalidSpec(String::from(
            "TLA spec missing 'Next =='",
        )));
    };
    let mut actions = Vec::new();
    for act_name in next_body
        .split("\\/")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(body) = defs.get(act_name) else {
            return Err(FormalError::InvalidSpec(format!(
                "Next references undefined action '{act_name}'"
            )));
        };
        let mut guards = Vec::new();
        let mut updates = Vec::new();
        for clause in body.split("/\\") {
            let trimmed = clause.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((lhs, _)) = trimmed.split_once('=')
                && lhs.trim().ends_with('\'')
            {
                updates.push(parse_update_assignment(trimmed)?);
            } else {
                guards.push(trimmed.to_owned());
            }
        }
        let guard = if guards.is_empty() {
            String::from("true")
        } else {
            guards.join(" && ")
        };
        actions.push(ActionSpec {
            name: act_name.to_owned(),
            guard,
            updates,
        });
    }
    let mut invariants = Vec::new();
    for (name, body) in &defs {
        if name.starts_with("Inv") || name.starts_with("Safety") {
            invariants.push(InvariantSpec {
                name: name.clone(),
                expr: body.clone(),
            });
        }
    }
    if invariants.is_empty() {
        return Err(FormalError::InvalidSpec(String::from(
            "TLA spec missing Invariant definition (Inv* or Safety*)",
        )));
    }
    Ok(StateMachineSpec {
        max_states,
        init,
        actions,
        invariants,
    })
}

fn canonical_state_key(state: &BTreeMap<String, ExprValue>) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in state.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{k}={}", v.display_str());
    }
    out
}

fn state_to_strings(state: &BTreeMap<String, ExprValue>) -> BTreeMap<String, String> {
    state
        .iter()
        .map(|(k, v)| (k.clone(), v.display_str()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterexampleTrace {
    pub model: String,
    pub invariant: Option<String>,
    pub seed: Option<u64>,
    pub steps: Vec<TraceStep>,
}

impl CounterexampleTrace {
    #[must_use]
    pub fn to_json(&self) -> String {
        let steps = self
            .steps
            .iter()
            .map(|step| {
                let state = step
                    .state
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
                    .collect();
                JsonValue::Object(vec![
                    (String::from("step"), JsonValue::U64(step.step as u64)),
                    (String::from("action"), JsonValue::Str(step.action.clone())),
                    (String::from("state"), JsonValue::Object(state)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("model"), JsonValue::Str(self.model.clone())),
            (
                String::from("invariant"),
                self.invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("seed"),
                self.seed.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (String::from("steps"), JsonValue::Array(steps)),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BfsOutcome {
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub states_explored: usize,
    pub max_depth: usize,
    pub violated_invariant: Option<String>,
    pub trace: Option<CounterexampleTrace>,
    pub detail: String,
}

fn check_invariants(
    spec: &StateMachineSpec,
    state: &BTreeMap<String, ExprValue>,
) -> Result<Option<String>, FormalError> {
    for inv in &spec.invariants {
        if !eval_expr(&inv.expr, state)?.as_bool()? {
            return Ok(Some(inv.name.clone()));
        }
    }
    Ok(None)
}

#[allow(clippy::missing_errors_doc)]
pub fn run_bfs_model_check(
    model_name: &str,
    spec: &StateMachineSpec,
    min_states: usize,
) -> Result<BfsOutcome, FormalError> {
    run_bfs_model_check_with_bounds(model_name, spec, min_states, 0, None, false)
}

#[allow(clippy::missing_errors_doc)]
pub fn run_bfs_model_check_with_bounds(
    model_name: &str,
    spec: &StateMachineSpec,
    min_states: usize,
    min_depth: usize,
    max_depth_limit: Option<usize>,
    allow_bounded: bool,
) -> Result<BfsOutcome, FormalError> {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(BTreeMap<String, ExprValue>, Vec<TraceStep>)> = VecDeque::new();
    let init_step = TraceStep {
        step: 0,
        action: String::from("Init"),
        state: state_to_strings(&spec.init),
    };
    if let Some(violated) = check_invariants(spec, &spec.init)? {
        let trace = CounterexampleTrace {
            model: model_name.to_owned(),
            invariant: Some(violated.clone()),
            seed: None,
            steps: vec![init_step],
        };
        let detail = format!("invariant '{violated}' violated in initial state");
        return Ok(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: violated.clone(),
                detail: detail.clone(),
                witness: trace.to_json(),
            },
            states_explored: 1,
            max_depth: 0,
            violated_invariant: Some(violated),
            trace: Some(trace),
            detail,
        });
    }
    visited.insert(canonical_state_key(&spec.init));
    queue.push_back((spec.init.clone(), vec![init_step]));

    let mut max_depth = 0usize;
    let mut bounded_reason: Option<String> = None;
    while let Some((state, path)) = queue.pop_front() {
        let depth = path.len().saturating_sub(1);
        max_depth = max_depth.max(depth);
        if let Some(limit) = max_depth_limit
            && depth >= limit
        {
            if spec.actions.iter().any(|a| {
                eval_expr(&a.guard, &state)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            }) {
                bounded_reason.get_or_insert_with(|| format!("MaxDepth({limit})"));
            }
            continue;
        }
        if let Some(violation) = expand_bfs_state(
            model_name,
            spec,
            &state,
            &path,
            &mut visited,
            &mut queue,
            &mut bounded_reason,
        )? {
            return Ok(violation);
        }
    }
    Ok(finalize_bfs_outcome(
        spec,
        visited.len(),
        max_depth,
        min_states,
        min_depth,
        bounded_reason,
        allow_bounded,
    ))
}

fn expand_bfs_state(
    model_name: &str,
    spec: &StateMachineSpec,
    state: &BTreeMap<String, ExprValue>,
    path: &[TraceStep],
    visited: &mut BTreeSet<String>,
    queue: &mut VecDeque<(BTreeMap<String, ExprValue>, Vec<TraceStep>)>,
    bounded_reason: &mut Option<String>,
) -> Result<Option<BfsOutcome>, FormalError> {
    for action in &spec.actions {
        if !eval_expr(&action.guard, state)?.as_bool()? {
            continue;
        }
        let mut next_state = state.clone();
        for (var, rhs) in &action.updates {
            next_state.insert(var.clone(), eval_expr(rhs, state)?);
        }
        let key = canonical_state_key(&next_state);
        if visited.contains(&key) {
            continue;
        }
        if visited.len() >= spec.max_states {
            bounded_reason.get_or_insert_with(|| format!("MaxStates({})", spec.max_states));
            break;
        }
        visited.insert(key);
        let mut next_path = path.to_vec();
        next_path.push(TraceStep {
            step: next_path.len(),
            action: action.name.clone(),
            state: state_to_strings(&next_state),
        });
        if let Some(violated) = check_invariants(spec, &next_state)? {
            let trace = CounterexampleTrace {
                model: model_name.to_owned(),
                invariant: Some(violated.clone()),
                seed: None,
                steps: next_path,
            };
            let detail = format!(
                "invariant '{violated}' violated after action '{}' ({} states explored)",
                action.name,
                visited.len()
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: violated.clone(),
                    detail: detail.clone(),
                    witness: trace.to_json(),
                },
                states_explored: visited.len(),
                max_depth: trace.steps.len().saturating_sub(1),
                violated_invariant: Some(violated),
                trace: Some(trace),
                detail,
            }));
        }
        queue.push_back((next_state, next_path));
    }
    Ok(None)
}

fn finalize_bfs_outcome(
    spec: &StateMachineSpec,
    states: usize,
    max_depth: usize,
    min_states: usize,
    min_depth: usize,
    bounded_reason: Option<String>,
    allow_bounded: bool,
) -> BfsOutcome {
    if states < min_states {
        let detail = format!("explored {states} state(s), below min_states floor {min_states}");
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                detail: detail.clone(),
            },
            states_explored: states,
            max_depth,
            violated_invariant: Some(String::from("min_states_floor")),
            trace: None,
            detail,
        };
    }
    if max_depth < min_depth {
        let detail = format!("reached depth {max_depth}, below min_depth floor {min_depth}");
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                detail: detail.clone(),
            },
            states_explored: states,
            max_depth,
            violated_invariant: Some(String::from("min_depth_floor")),
            trace: None,
            detail,
        };
    }
    if let Some(reason) = bounded_reason {
        let verdict = ProofVerdict::Bounded {
            states: states as u64,
            depth: max_depth as u64,
            reason: reason.clone(),
        };
        let passed = verdict.is_admissible(allow_bounded);
        let detail = if passed {
            format!(
                "bounded search stopped at {reason} across {states} state(s) (allow_bounded=true)"
            )
        } else {
            format!(
                "bounded search stopped at {reason} across {states} state(s); exhaustive Proved verdict required"
            )
        };
        return BfsOutcome {
            passed,
            verdict,
            states_explored: states,
            max_depth,
            violated_invariant: (!passed).then(|| String::from("bounded_cutoff")),
            trace: None,
            detail,
        };
    }
    let detail = format!(
        "all {} invariant(s) held across {states} reachable state(s) (depth={max_depth})",
        spec.invariants.len()
    );
    BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: states as u64,
            depth: max_depth as u64,
            detail: detail.clone(),
        },
        states_explored: states,
        max_depth,
        violated_invariant: None,
        trace: None,
        detail,
    }
}

pub(super) fn resolve_kani_cmd<'a>(
    meta: &'a FormalMeta,
    prover_override: &'a str,
    env_kani: &'a str,
) -> &'a str {
    if !prover_override.trim().is_empty() {
        prover_override
    } else if !meta.kani_cmd.trim().is_empty() {
        meta.kani_cmd.as_str()
    } else if !env_kani.trim().is_empty() {
        env_kani
    } else {
        "cargo kani"
    }
}

pub(super) struct KaniCoverSummary {
    pub(super) check_satisfied: u64,
    summary_satisfied: u64,
    pub(super) unsatisfied: Vec<String>,
    saw_verification_success: bool,
}

fn parse_kani_cover_summary_line(line: &str) -> Option<(u64, u64)> {
    let lower = line.to_ascii_lowercase();
    if !lower.contains("cover propert") || !lower.contains("satisfied") {
        return None;
    }
    let stripped = line.trim_start_matches('*').trim();
    let mut toks = stripped.split_whitespace();
    let sat = toks.next()?.parse::<u64>().ok()?;
    let of_tok = toks.next()?;
    let total = toks.next()?.parse::<u64>().ok()?;
    (of_tok == "of").then_some((sat, total))
}

fn parse_kani_status_value(line: &str) -> Option<&str> {
    let trimmed = line.trim().trim_start_matches('-').trim();
    let (label, rest) = trimmed.split_once(':')?;
    label
        .trim()
        .eq_ignore_ascii_case("status")
        .then(|| rest.split_whitespace().next())
        .flatten()
}

pub(super) fn parse_kani_cover_output(combined: &str) -> KaniCoverSummary {
    let mut summary = KaniCoverSummary {
        check_satisfied: 0,
        summary_satisfied: 0,
        unsatisfied: Vec::new(),
        saw_verification_success: false,
    };
    let mut in_cover_check = false;
    for raw_line in combined.lines() {
        let line = raw_line.trim();
        let upper = line.to_ascii_uppercase();
        if line.contains("VERIFICATION:- SUCCESSFUL") {
            summary.saw_verification_success = true;
        }
        if let Some((sat, total)) = parse_kani_cover_summary_line(line) {
            if sat < total {
                summary.unsatisfied.push(line.to_owned());
            } else if total > 0 {
                summary.summary_satisfied = summary.summary_satisfied.max(sat);
            }
            in_cover_check = false;
            continue;
        }
        if upper.starts_with("CHECK ") {
            in_cover_check = upper.contains(".COVER.")
                || upper.contains("COVER")
                || line.contains("kani::cover");
            continue;
        }
        if line.is_empty() || upper.starts_with("SUMMARY:") || upper.starts_with("CHECKING HARNESS")
        {
            in_cover_check = false;
            continue;
        }
        if in_cover_check && let Some(status) = parse_kani_status_value(line) {
            let st_upper = status.to_ascii_uppercase();
            if matches!(st_upper.as_str(), "UNSATISFIED" | "UNREACHABLE" | "FAILURE") {
                summary.unsatisfied.push(line.to_owned());
            } else if st_upper == "SATISFIED" {
                summary.check_satisfied += 1;
            }
            in_cover_check = false;
            continue;
        }
        let is_cover_line = upper.contains("COVER") || line.contains("kani::cover");
        if is_cover_line && (upper.contains("UNSATISFIED") || upper.contains("UNREACHABLE")) {
            summary.unsatisfied.push(line.to_owned());
        } else if is_cover_line && upper.contains("SATISFIED") {
            summary.check_satisfied += 1;
        }
    }
    summary
}

fn evaluate_kani_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    executor: &dyn CommandExecutor,
) -> BfsOutcome {
    let mut findings = Vec::new();
    audit_kani_file(&model.spec, spec_text, &mut findings);
    for src_rel in &model.sources {
        if let Ok(raw) = fs::read_to_string(root.join(src_rel)) {
            audit_kani_file(src_rel, &raw, &mut findings);
        }
    }
    if let Some(first) = findings.first() {
        return unknown_outcome(first.reason, "kani_anti_vacuity", first.message.clone());
    }
    let env_kani = first_env_var(&["RATCHET_KANI_CMD"]);
    let kani_cmd = resolve_kani_cmd(meta, prover_override, &env_kani);
    let out = executor.run_shell(kani_cmd, root);
    let combined = format!("{}\n{}", out.stdout, out.stderr);
    let summary = parse_kani_cover_output(&combined);
    if out.exit_code != 0 || combined.contains("VERIFICATION:- FAILED") {
        let detail = format!("Kani verification failed (exit={})", out.exit_code);
        return BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("kani_proof"),
                detail: detail.clone(),
                witness: combined.trim().to_owned(),
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("kani_proof")),
            trace: None,
            detail,
        };
    }
    if !summary.unsatisfied.is_empty() {
        return unknown_outcome(
            UnknownReason::IncompleteSpace,
            "kani_cover_unsatisfied",
            format!(
                "Kani cover property unsatisfied: {}",
                summary.unsatisfied[0]
            ),
        );
    }
    let satisfied_covers = summary.check_satisfied.max(summary.summary_satisfied);
    if satisfied_covers == 0 {
        return if summary.saw_verification_success {
            unknown_outcome(
                UnknownReason::EmptyProperties,
                "kani_no_satisfied_covers",
                String::from("Kani reported zero satisfied cover properties"),
            )
        } else {
            unknown_outcome(
                UnknownReason::NoTrials,
                "kani_no_harnesses",
                String::from("Kani executed zero verification harnesses"),
            )
        };
    }
    let detail = format!("Kani proved harnesses ({satisfied_covers} cover check(s) satisfied)");
    BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: satisfied_covers,
            depth: 1,
            detail: detail.clone(),
        },
        states_explored: usize::try_from(satisfied_covers).unwrap_or(1),
        max_depth: 1,
        violated_invariant: None,
        trace: None,
        detail,
    }
}

fn evaluate_dst_spec(
    root: &Path,
    spec_text: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    let parsed = parse_toml(spec_text).map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
    if let Some(cmd) = parsed
        .get("command")
        .or_else(|| parsed.get("cmd"))
        .and_then(TomlValue::as_str)
    {
        let seeds_spec = match parsed.get("seeds") {
            Some(TomlValue::Int(n)) => Some(n.to_string()),
            Some(TomlValue::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let mut reach_sites = Vec::new();
        for raw in toml_string_list(&parsed, "reach_sites")? {
            reach_sites.push(
                ReachSiteSpec::parse(&raw).map_err(|e| FormalError::InvalidSpec(e.to_string()))?,
            );
        }
        let rep = run_target_dst_campaign(
            root,
            &TargetDstOptions {
                command: Some(cmd.to_owned()),
                seeds_spec,
                reach_sites,
                ..TargetDstOptions::default()
            },
            executor,
        )
        .map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
        return Ok(BfsOutcome {
            passed: rep.passed,
            verdict: rep.verdict,
            states_explored: usize::try_from(rep.accepted_trials).unwrap_or(0),
            max_depth: 1,
            violated_invariant: (!rep.passed).then(|| String::from("dst_campaign")),
            trace: None,
            detail: rep.detail,
        });
    }
    let scenario = toml_opt_str(&parsed, "scenario", "all");
    let seeds = parsed
        .get("seeds")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(16);
    let inject_bug = parsed
        .get("inject_bug")
        .and_then(TomlValue::as_bool)
        .unwrap_or(false);
    let report = run_dst_suite(&DstOptions {
        scenario,
        seeds,
        exact_seed: None,
        inject_bug,
    })
    .map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
    let failing = report.outcomes.iter().find(|o| !o.passed);
    let trace = failing.map(|f| CounterexampleTrace {
        model: f.scenario.clone(),
        invariant: f.violated_invariant.clone(),
        seed: f.failing_seed,
        steps: f.trace.clone(),
    });
    Ok(BfsOutcome {
        passed: report.passed,
        verdict: report.verdict,
        states_explored: usize::try_from(report.total_seeds).unwrap_or(1),
        max_depth: failing.map_or(0, |f| f.trace.len().saturating_sub(1)),
        violated_invariant: failing.and_then(|f| f.violated_invariant.clone()),
        trace,
        detail: if report.passed {
            format!("DST passed across {} seed(s)", report.total_seeds)
        } else {
            failing.map_or_else(String::new, |f| f.detail.clone())
        },
    })
}

fn uses_full_tla_prover(model: &ModelEntry, prover_cmd: &str) -> bool {
    model.backend == FormalBackend::Tla
        && is_tla_extension(&model.spec)
        && (!model.config.is_empty()
            || !model.hazard_reachability.is_empty()
            || !model.driver_cmd.is_empty()
            || !model.driver_pkg.is_empty()
            || (!prover_cmd.trim().is_empty() && !prover_cmd.contains(' ')))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_single_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_cmd: &str,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> Result<(BfsOutcome, Option<bool>), FormalError> {
    if uses_full_tla_prover(model, prover_cmd) {
        return evaluate_full_tla_workflow(
            root,
            meta,
            model,
            spec_text,
            prover_cmd,
            all_bites,
            options,
            allow_bounded,
            executor,
        );
    }
    match model.backend {
        FormalBackend::Lean => evaluate_lean_model(
            root,
            meta,
            model,
            spec_text,
            prover_cmd,
            &options.seed,
            executor,
        )
        .map(|out| (out, None)),
        FormalBackend::Aeneas => evaluate_aeneas_model(
            root,
            meta,
            model,
            spec_text,
            prover_cmd,
            &options.seed,
            executor,
        )
        .map(|out| (out, None)),
        FormalBackend::Kani => Ok((
            evaluate_kani_model(root, meta, model, spec_text, prover_cmd, executor),
            None,
        )),
        FormalBackend::Dst => {
            if !prover_cmd.trim().is_empty() {
                return Ok((
                    evaluate_external_prover(root, model, prover_cmd, allow_bounded, executor),
                    None,
                ));
            }
            Ok((evaluate_dst_spec(root, spec_text, executor)?, None))
        }
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => {
            if !prover_cmd.trim().is_empty() {
                return Ok((
                    evaluate_external_prover(root, model, prover_cmd, allow_bounded, executor),
                    None,
                ));
            }
            let spec = if is_tla_extension(&model.spec) {
                parse_tla_spec(spec_text, model.max_states)?
            } else {
                parse_toml_spec(spec_text, model.max_states)?
            };
            run_bfs_model_check_with_bounds(
                &model.name,
                &spec,
                model.min_states,
                model.min_depth,
                model.max_depth,
                allow_bounded,
            )
            .map(|out| (out, None))
        }
    }
}

fn synthesize_fault_spec(model: &ModelEntry, spec_text: &str) -> String {
    match model.backend {
        FormalBackend::Lean | FormalBackend::Aeneas => {
            format!("{spec_text}\ntheorem planted_bite_fault : True := by\n  sorry\n")
        }
        FormalBackend::Kani => {
            String::from("#[kani::proof]\nfn planted_vacuous_kani() {\n    let _x: u8 = 1;\n}\n")
        }
        FormalBackend::Dst => {
            if spec_text.contains("inject_bug = false") {
                spec_text.replace("inject_bug = false", "inject_bug = true")
            } else {
                format!("{spec_text}\ninject_bug = true\n")
            }
        }
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => {
            if is_tla_extension(&model.spec) {
                format!("{spec_text}\nInvPlantedBite == 1 = 0\n")
            } else {
                format!(
                    "{spec_text}\n[[invariant]]\nname = \"planted_bite_violation\"\nexpr = \"1 == 0\"\n"
                )
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_prove_bite_for_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_cmd: &str,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    allow_bounded: bool,
    executor: &dyn CommandExecutor,
) -> Result<bool, FormalError> {
    let matching = matching_bites_for_model(model, all_bites);
    if !matching.is_empty() {
        for mb in matching {
            if mb.find.is_empty()
                || !spec_text.contains(&mb.find)
                || !is_concrete_violation_name(&mb.expect_violation)
            {
                return Ok(false);
            }
            let mutated = spec_text.replacen(&mb.find, &mb.replace, 1);
            let eval_res = evaluate_single_model(
                root,
                meta,
                model,
                &mutated,
                prover_cmd,
                &[],
                options,
                allow_bounded,
                executor,
            );
            let (fault_out, _) = eval_res?;
            let matched_expect = fault_out
                .violated_invariant
                .as_deref()
                .is_some_and(|v| v == mb.expect_violation)
                || fault_out.detail.contains(&mb.expect_violation);
            if fault_out.passed || !matched_expect {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    let fault_text = if model.planted_fault_spec.trim().is_empty() {
        synthesize_fault_spec(model, spec_text)
    } else {
        fs::read_to_string(root.join(&model.planted_fault_spec))
            .map_err(|e| FormalError::Io(format!("{}: {e}", model.planted_fault_spec)))?
    };
    evaluate_single_model(
        root,
        meta,
        model,
        &fault_text,
        prover_cmd,
        &[],
        options,
        allow_bounded,
        executor,
    )
    .map(|(fault_out, _)| !fault_out.passed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct CheckOptions {
    pub manifest: PathBuf,
    pub model_filter: Option<String>,
    pub prover_cmd_override: Option<String>,
    pub seed: String,
    pub no_cache: bool,
    pub prove_bite: bool,
    pub model_bites_only: bool,
    pub allow_bounded: bool,
}

impl CheckOptions {
    #[must_use]
    pub fn new(manifest: PathBuf) -> Self {
        Self {
            manifest,
            model_filter: None,
            prover_cmd_override: None,
            seed: String::from(DEFAULT_FORMAL_SEED),
            no_cache: false,
            prove_bite: false,
            model_bites_only: false,
            allow_bounded: false,
        }
    }
}

fn load_optional_model_bites(root: &Path) -> Result<Vec<ModelBite>, FormalError> {
    let path = root.join(MODEL_BITES_PATH);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(FormalError::from)?;
    parse_model_bites(&text)
}

fn cached_outcome_from_record(hit: &CacheRecord) -> BfsOutcome {
    BfsOutcome {
        passed: hit.passed,
        verdict: hit.verdict.clone(),
        states_explored: hit.states_explored,
        max_depth: hit.max_depth,
        violated_invariant: hit.violated_invariant.clone(),
        trace: None,
        detail: hit.detail.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_single_manifest_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    all_bites: &[ModelBite],
    options: &CheckOptions,
    cache: &mut BTreeMap<String, CacheRecord>,
    cache_dirty: &mut bool,
    executor: &dyn CommandExecutor,
) -> Result<ModelCheckResult, FormalError> {
    let allow_bounded = options.allow_bounded || model.allow_bounded;
    let effective_prover = options
        .prover_cmd_override
        .as_deref()
        .unwrap_or(model.prover_cmd.as_str());
    let cache_key = compute_cache_key(
        root,
        &options.manifest,
        meta,
        model,
        effective_prover,
        allow_bounded,
        options.model_bites_only,
        &options.seed,
    );
    let spec_text = fs::read_to_string(root.join(&model.spec))
        .map_err(|e| FormalError::Io(format!("{}: {e}", model.spec)))?;

    let (mut outcome, cached, mut bite_verified) = if !options.no_cache
        && !options.prove_bite
        && let Some(hit) = cache.get(&cache_key)
    {
        (cached_outcome_from_record(hit), true, None)
    } else {
        let (fresh, inline_bite) = evaluate_single_model(
            root,
            meta,
            model,
            &spec_text,
            effective_prover,
            all_bites,
            options,
            allow_bounded,
            executor,
        )?;
        cache.insert(
            cache_key.clone(),
            CacheRecord {
                name: model.name.clone(),
                backend: String::from(model.backend.as_str()),
                passed: fresh.passed,
                verdict: fresh.verdict.clone(),
                states_explored: fresh.states_explored,
                max_depth: fresh.max_depth,
                violated_invariant: fresh.violated_invariant.clone(),
                detail: fresh.detail.clone(),
            },
        );
        *cache_dirty = true;
        (fresh, false, inline_bite)
    };

    if options.prove_bite && outcome.passed && bite_verified.is_none() {
        let killed = verify_prove_bite_for_model(
            root,
            meta,
            model,
            &spec_text,
            effective_prover,
            all_bites,
            options,
            allow_bounded,
            executor,
        )?;
        if killed {
            bite_verified = Some(true);
        } else {
            bite_verified = Some(false);
            outcome.passed = false;
            outcome.violated_invariant = Some(String::from("model_bite_failed"));
            outcome.detail =
                String::from("model bite failed: planted violation was not caught by formal check");
            outcome.verdict = ProofVerdict::Violated {
                invariant: String::from("model_bite_failed"),
                detail: outcome.detail.clone(),
                witness: model.name.clone(),
            };
        }
    }

    Ok(ModelCheckResult {
        name: model.name.clone(),
        backend: String::from(model.backend.as_str()),
        passed: outcome.passed,
        verdict: outcome.verdict,
        cached,
        cache_key,
        states_explored: outcome.states_explored,
        max_depth: outcome.max_depth,
        violated_invariant: outcome.violated_invariant,
        detail: outcome.detail,
        bite_verified,
        trace: outcome.trace,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn run_formal_check(
    root: &Path,
    options: &CheckOptions,
    executor: &dyn CommandExecutor,
) -> Result<FormalCheckReport, FormalError> {
    let resolved_root = resolve_formal_root(root);
    let root = resolved_root.as_path();
    let manifest = load_manifest(&options.manifest)?;
    let all_bites = load_optional_model_bites(root)?;
    let mut cache = load_cache(root);
    let mut cache_dirty = false;
    let mut results = Vec::new();
    let mut all_passed = true;
    let mut aggregate_verdict: Option<ProofVerdict> = None;

    for model in &manifest.models {
        if let Some(target) = &options.model_filter
            && model.name != *target
        {
            continue;
        }
        let res = check_single_manifest_model(
            root,
            &manifest.meta,
            model,
            &all_bites,
            options,
            &mut cache,
            &mut cache_dirty,
            executor,
        )?;
        if !res.passed {
            all_passed = false;
        }
        aggregate_verdict = Some(match aggregate_verdict.take() {
            Some(prev) => prev.meet(res.verdict.clone()),
            None => res.verdict.clone(),
        });
        results.push(res);
    }

    let Some(verdict) = aggregate_verdict else {
        return Err(FormalError::InvalidManifest(String::from(
            "no matching model found in manifest",
        )));
    };
    if cache_dirty {
        save_cache(root, &cache)?;
    }
    Ok(FormalCheckReport {
        passed: all_passed,
        verdict,
        results,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn write_first_trace(report: &FormalCheckReport, dest: &Path) -> Result<bool, FormalError> {
    let Some(trace) = report.results.iter().find_map(|r| r.trace.as_ref()) else {
        return Ok(false);
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| FormalError::Io(e.to_string()))?;
    }
    fs::write(dest, trace.to_json()).map_err(|e| FormalError::Io(e.to_string()))?;
    Ok(true)
}
