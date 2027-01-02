use crate::formal::ExprValue;
use crate::json::JsonValue;
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{FormalDeepError, expr_as_int, format_state_label, json_state_obj, state_to_strings};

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

pub(super) fn expr_to_smt(expr: &PolicyExpr) -> String {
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

pub(super) fn unique_temp_file(prefix: &str, ext: &str) -> PathBuf {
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
