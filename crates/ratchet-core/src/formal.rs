use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use crate::crypto::sha256_hex;
use crate::dst::{DstOptions, TraceStep, run_dst_suite};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};

pub const MANIFEST_PATH: &str = "formal/manifest.toml";
pub const CACHE_PATH: &str = ".ratchet/formal-cache.json";
pub const CACHE_VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormalError {
    InvalidBackend(String),
    AlreadyExists(String),
    InvalidManifest(String),
    InvalidSpec(String),
    InvalidExpr(String),
    InvalidTrace(String),
    Io(String),
}

impl fmt::Display for FormalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBackend(name) => write!(f, "unknown formal backend '{name}'"),
            Self::AlreadyExists(path) => {
                write!(f, "{path} already exists (use --force to overwrite)")
            }
            Self::InvalidManifest(msg) => write!(f, "invalid formal manifest: {msg}"),
            Self::InvalidSpec(msg) => write!(f, "invalid formal spec: {msg}"),
            Self::InvalidExpr(msg) => write!(f, "invalid expression: {msg}"),
            Self::InvalidTrace(msg) => write!(f, "invalid counterexample trace: {msg}"),
            Self::Io(msg) => write!(f, "formal I/O error: {msg}"),
        }
    }
}

impl std::error::Error for FormalError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormalBackend {
    Tla,
    Quint,
    Lean,
    Bounded,
    Stateful,
    Dst,
}

impl FormalBackend {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, FormalError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tla" | "state-machine-spec" | "tla-spec" => Ok(Self::Tla),
            "quint" | "state-machine-json" => Ok(Self::Quint),
            "lean" | "theorem-proof" => Ok(Self::Lean),
            "bounded" | "bounded-checker" => Ok(Self::Bounded),
            "stateful" | "stateful-model" => Ok(Self::Stateful),
            "dst" | "deterministic-sim" => Ok(Self::Dst),
            other => Err(FormalError::InvalidBackend(other.to_owned())),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tla => "tla",
            Self::Quint => "quint",
            Self::Lean => "lean",
            Self::Bounded => "bounded",
            Self::Stateful => "stateful",
            Self::Dst => "dst",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    pub name: String,
    pub backend: FormalBackend,
    pub spec: String,
    pub mirrors: Vec<String>,
    pub prover_cmd: String,
    pub prover_version: String,
    pub allowed_axioms: Vec<String>,
    pub differential_cmd: String,
    pub max_states: usize,
    pub min_states: usize,
    pub planted_fault_spec: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalManifest {
    pub version: u64,
    pub models: Vec<ModelEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitReport {
    pub backend: String,
    pub manifest_path: String,
    pub spec_path: String,
    pub files_written: Vec<String>,
}

impl InitReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let written = self
            .files_written
            .iter()
            .map(|p| JsonValue::Str(p.clone()))
            .collect();
        JsonValue::Object(vec![
            (
                String::from("backend"),
                JsonValue::Str(self.backend.clone()),
            ),
            (
                String::from("manifest_path"),
                JsonValue::Str(self.manifest_path.clone()),
            ),
            (
                String::from("spec_path"),
                JsonValue::Str(self.spec_path.clone()),
            ),
            (String::from("files_written"), JsonValue::Array(written)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        format!(
            "initialized formal verification (backend={})\n  manifest: {}\n  spec:     {}\n",
            self.backend, self.manifest_path, self.spec_path
        )
    }
}

fn starter_spec_content(backend: FormalBackend, name: &str) -> (String, String) {
    match backend {
        FormalBackend::Lean => (
            format!("formal/{name}.proof"),
            format!(
                "theorem {name}_preserves_bounds (n : Nat) : n <= n := by\n  exact Nat.le_refl n\n"
            ),
        ),
        FormalBackend::Dst => (
            format!("formal/{name}.toml"),
            String::from("scenario = \"all\"\nseeds = 16\ninject_bug = false\n"),
        ),
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => (
            format!("formal/{name}.toml"),
            String::from(
                "max_states = 2000\n\n\
                 [init]\n\
                 locked = false\n\
                 count = 0\n\n\
                 [[action]]\n\
                 name = \"acquire\"\n\
                 guard = \"locked == false && count < 3\"\n\
                 updates = [\"locked = true\", \"count = count + 1\"]\n\n\
                 [[action]]\n\
                 name = \"release\"\n\
                 guard = \"locked == true\"\n\
                 updates = [\"locked = false\"]\n\n\
                 [[invariant]]\n\
                 name = \"bounded_count\"\n\
                 expr = \"count <= 3\"\n",
            ),
        ),
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn init_formal(
    root: &Path,
    backend_raw: &str,
    model_name: &str,
    force: bool,
) -> Result<InitReport, FormalError> {
    let backend = FormalBackend::parse(backend_raw)?;
    let name = model_name.trim();
    if name.is_empty() {
        return Err(FormalError::InvalidManifest(String::from(
            "model name must not be empty",
        )));
    }
    let manifest_rel = String::from(MANIFEST_PATH);
    let (spec_rel, spec_body) = starter_spec_content(backend, name);
    let manifest_file = root.join(&manifest_rel);
    let spec_file = root.join(&spec_rel);
    if !force && manifest_file.exists() {
        return Err(FormalError::AlreadyExists(manifest_rel));
    }
    if !force && spec_file.exists() {
        return Err(FormalError::AlreadyExists(spec_rel));
    }
    let manifest_parent = manifest_file.parent().unwrap_or(root);
    fs::create_dir_all(manifest_parent).map_err(|e| FormalError::Io(e.to_string()))?;
    let manifest_body = format!(
        "version = 1\n\n\
         [[model]]\n\
         name = \"{name}\"\n\
         backend = \"{}\"\n\
         spec = \"{spec_rel}\"\n\
         mirrors = []\n\
         prover_version = \"builtin-1\"\n\
         min_states = 1\n\
         max_states = 2000\n",
        backend.as_str()
    );
    fs::write(&manifest_file, manifest_body).map_err(|e| FormalError::Io(e.to_string()))?;
    fs::write(&spec_file, spec_body).map_err(|e| FormalError::Io(e.to_string()))?;
    Ok(InitReport {
        backend: String::from(backend.as_str()),
        manifest_path: manifest_rel.clone(),
        spec_path: spec_rel.clone(),
        files_written: vec![manifest_rel, spec_rel],
    })
}

fn toml_string_list(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
) -> Result<Vec<String>, FormalError> {
    let Some(val) = table.get(key) else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(FormalError::InvalidManifest(format!(
            "'{key}' must be an array of strings"
        )));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(FormalError::InvalidManifest(format!(
                "'{key}' entries must be strings"
            )));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn toml_opt_str(table: &BTreeMap<String, TomlValue>, key: &str, default: &str) -> String {
    table
        .get(key)
        .and_then(TomlValue::as_str)
        .map_or_else(|| default.to_owned(), str::to_owned)
}

fn toml_opt_usize(table: &BTreeMap<String, TomlValue>, key: &str, default: usize) -> usize {
    table
        .get(key)
        .and_then(TomlValue::as_i64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(default)
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_manifest(text: &str) -> Result<FormalManifest, FormalError> {
    let parsed = parse_toml(text).map_err(|e| FormalError::InvalidManifest(e.to_string()))?;
    let version = parsed
        .get("version")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(1);
    let Some(raw_models) = parsed.get("model").and_then(TomlValue::as_array) else {
        return Err(FormalError::InvalidManifest(String::from(
            "missing [[model]] entries",
        )));
    };
    if raw_models.is_empty() {
        return Err(FormalError::InvalidManifest(String::from(
            "[[model]] must contain at least one model",
        )));
    }
    let mut models = Vec::with_capacity(raw_models.len());
    for item in raw_models {
        let Some(tbl) = item.as_table() else {
            return Err(FormalError::InvalidManifest(String::from(
                "[[model]] entry must be a table",
            )));
        };
        let name = toml_opt_str(tbl, "name", "");
        if name.trim().is_empty() {
            return Err(FormalError::InvalidManifest(String::from(
                "[[model]] missing non-empty 'name'",
            )));
        }
        let backend_raw = toml_opt_str(tbl, "backend", "");
        let backend = FormalBackend::parse(&backend_raw)?;
        let spec = toml_opt_str(tbl, "spec", "");
        if spec.trim().is_empty() {
            return Err(FormalError::InvalidManifest(format!(
                "model '{name}' missing 'spec'"
            )));
        }
        models.push(ModelEntry {
            name,
            backend,
            spec,
            mirrors: toml_string_list(tbl, "mirrors")?,
            prover_cmd: toml_opt_str(tbl, "prover_cmd", ""),
            prover_version: toml_opt_str(tbl, "prover_version", "builtin-1"),
            allowed_axioms: toml_string_list(tbl, "allowed_axioms")?,
            differential_cmd: toml_opt_str(tbl, "differential_cmd", ""),
            max_states: toml_opt_usize(tbl, "max_states", 10_000),
            min_states: toml_opt_usize(tbl, "min_states", 1),
            planted_fault_spec: toml_opt_str(tbl, "planted_fault_spec", ""),
        });
    }
    Ok(FormalManifest { version, models })
}

#[allow(clippy::missing_errors_doc)]
pub fn load_manifest(path: &Path) -> Result<FormalManifest, FormalError> {
    let text = fs::read_to_string(path).map_err(|e| FormalError::Io(e.to_string()))?;
    parse_manifest(&text)
}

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
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(BTreeMap<String, ExprValue>, Vec<TraceStep>)> = VecDeque::new();
    let init_step = TraceStep {
        step: 0,
        action: String::from("Init"),
        state: state_to_strings(&spec.init),
    };
    if let Some(violated) = check_invariants(spec, &spec.init)? {
        return Ok(BfsOutcome {
            passed: false,
            states_explored: 1,
            max_depth: 0,
            violated_invariant: Some(violated.clone()),
            trace: Some(CounterexampleTrace {
                model: model_name.to_owned(),
                invariant: Some(violated.clone()),
                seed: None,
                steps: vec![init_step],
            }),
            detail: format!("invariant '{violated}' violated in initial state"),
        });
    }
    visited.insert(canonical_state_key(&spec.init));
    queue.push_back((spec.init.clone(), vec![init_step]));

    let mut max_depth = 0usize;
    while let Some((state, path)) = queue.pop_front() {
        let depth = path.len().saturating_sub(1);
        if depth > max_depth {
            max_depth = depth;
        }
        for action in &spec.actions {
            if !eval_expr(&action.guard, &state)?.as_bool()? {
                continue;
            }
            let mut next_state = state.clone();
            for (var, rhs) in &action.updates {
                let val = eval_expr(rhs, &state)?;
                next_state.insert(var.clone(), val);
            }
            let key = canonical_state_key(&next_state);
            if visited.contains(&key) {
                continue;
            }
            if visited.len() >= spec.max_states {
                break;
            }
            visited.insert(key);
            let mut next_path = path.clone();
            next_path.push(TraceStep {
                step: next_path.len(),
                action: action.name.clone(),
                state: state_to_strings(&next_state),
            });
            if let Some(violated) = check_invariants(spec, &next_state)? {
                return Ok(BfsOutcome {
                    passed: false,
                    states_explored: visited.len(),
                    max_depth: next_path.len().saturating_sub(1),
                    violated_invariant: Some(violated.clone()),
                    trace: Some(CounterexampleTrace {
                        model: model_name.to_owned(),
                        invariant: Some(violated.clone()),
                        seed: None,
                        steps: next_path,
                    }),
                    detail: format!(
                        "invariant '{violated}' violated after action '{}' ({} states explored)",
                        action.name,
                        visited.len()
                    ),
                });
            }
            queue.push_back((next_state, next_path));
        }
    }

    if visited.len() < min_states {
        return Ok(BfsOutcome {
            passed: false,
            states_explored: visited.len(),
            max_depth,
            violated_invariant: Some(String::from("min_states_floor")),
            trace: None,
            detail: format!(
                "explored {} state(s), below min_states floor {min_states}",
                visited.len()
            ),
        });
    }

    Ok(BfsOutcome {
        passed: true,
        states_explored: visited.len(),
        max_depth,
        violated_invariant: None,
        trace: None,
        detail: format!(
            "all {} invariant(s) held across {} reachable state(s) (depth={max_depth})",
            spec.invariants.len(),
            visited.len()
        ),
    })
}

fn strip_proof_comments(text: &str) -> Vec<(usize, String)> {
    let mut lines = Vec::new();
    let mut in_block = false;
    for (idx, raw_line) in text.lines().enumerate() {
        let mut cleaned = String::new();
        let bytes = raw_line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if in_block {
                if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'/') {
                    in_block = false;
                    i += 2;
                } else {
                    i += 1;
                }
            } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'-') {
                in_block = true;
                i += 2;
            } else if (bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-')) || bytes[i] == b'#' {
                break;
            } else {
                cleaned.push(bytes[i] as char);
                i += 1;
            }
        }
        lines.push((idx + 1, cleaned));
    }
    lines
}

fn split_ident_words(line: &str) -> Vec<&str> {
    line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect()
}

#[must_use]
pub fn scan_proof_text(text: &str, allowed_axioms: &[String]) -> Vec<String> {
    let allowed: BTreeSet<&str> = allowed_axioms.iter().map(String::as_str).collect();
    let mut findings = Vec::new();
    for (line_no, cleaned) in strip_proof_comments(text) {
        let words = split_ident_words(&cleaned);
        for (pos, word) in words.iter().enumerate() {
            if *word == "sorry" || *word == "admit" {
                findings.push(format!("line {line_no}: forbidden proof escape '{word}'"));
            } else if *word == "axiom" {
                let axiom_name = words.get(pos + 1).copied().unwrap_or("<unnamed>");
                if !allowed.contains(axiom_name) {
                    findings.push(format!(
                        "line {line_no}: unapproved axiom '{axiom_name}' not in allowed_axioms"
                    ));
                }
            }
        }
    }
    findings
}

fn parse_tlc_trace(model_name: &str, text: &str) -> Option<CounterexampleTrace> {
    let mut invariant: Option<String> = None;
    let mut steps: Vec<TraceStep> = Vec::new();
    let mut current_action: Option<String> = None;
    let mut current_state: BTreeMap<String, String> = BTreeMap::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((_, rest)) = trimmed.split_once("Invariant ")
            && let Some(inv_name) = rest.strip_suffix(" is violated.")
        {
            invariant = Some(inv_name.trim().to_owned());
        }
        if trimmed.starts_with("State ")
            && let Some((_, after_colon)) = trimmed.split_once(':')
        {
            if let Some(act) = current_action.take() {
                steps.push(TraceStep {
                    step: steps.len(),
                    action: act,
                    state: std::mem::take(&mut current_state),
                });
            }
            let act_label = after_colon
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .split_whitespace()
                .next()
                .unwrap_or("Step");
            current_action = Some(if act_label == "Initial" {
                String::from("Init")
            } else {
                act_label.to_owned()
            });
        } else if current_action.is_some()
            && let Some(assign) = trimmed.strip_prefix("/\\")
            && let Some((k, v)) = assign.split_once('=')
        {
            current_state.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    if let Some(act) = current_action.take() {
        steps.push(TraceStep {
            step: steps.len(),
            action: act,
            state: current_state,
        });
    }
    if steps.is_empty() {
        return None;
    }
    Some(CounterexampleTrace {
        model: model_name.to_owned(),
        invariant,
        seed: None,
        steps,
    })
}

fn json_state_map(val: &JsonValue) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(fields) = val.as_object() {
        for (k, v) in fields {
            let rendered = match v {
                JsonValue::Str(s) => s.clone(),
                other => other.to_json(),
            };
            out.insert(k.clone(), rendered);
        }
    }
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_trace_input(text: &str) -> Result<CounterexampleTrace, FormalError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FormalError::InvalidTrace(String::from("empty trace input")));
    }
    if trimmed.starts_with('{') {
        let val = parse_json(trimmed).map_err(|e| FormalError::InvalidTrace(e.to_string()))?;
        let model = val
            .get("model")
            .and_then(JsonValue::as_str)
            .unwrap_or("model")
            .to_owned();
        let invariant = val
            .get("invariant")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let seed = val.get("seed").and_then(JsonValue::as_u64);
        let raw_steps = val
            .get("steps")
            .or_else(|| val.get("trace"))
            .or_else(|| val.get("states"))
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                FormalError::InvalidTrace(String::from(
                    "JSON trace must contain 'steps', 'trace', or 'states' array",
                ))
            })?;
        let mut steps = Vec::with_capacity(raw_steps.len());
        for (idx, item) in raw_steps.iter().enumerate() {
            let action = item.get("action").and_then(JsonValue::as_str).map_or_else(
                || {
                    if idx == 0 {
                        String::from("Init")
                    } else {
                        format!("step_{idx}")
                    }
                },
                str::to_owned,
            );
            let state = item
                .get("state")
                .map_or_else(|| json_state_map(item), json_state_map);
            steps.push(TraceStep {
                step: idx,
                action,
                state,
            });
        }
        if steps.is_empty() {
            return Err(FormalError::InvalidTrace(String::from(
                "trace contains zero steps",
            )));
        }
        return Ok(CounterexampleTrace {
            model,
            invariant,
            seed,
            steps,
        });
    }
    parse_tlc_trace("model", trimmed).ok_or_else(|| {
        FormalError::InvalidTrace(String::from(
            "could not parse trace as JSON or state-machine counterexample",
        ))
    })
}

fn format_state_label(state: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::with_capacity(state.len());
    for (k, v) in state {
        parts.push(format!("{k}={v}"));
    }
    parts.join(", ")
}

#[must_use]
pub fn render_mermaid_statechart(trace: &CounterexampleTrace) -> String {
    let mut out = String::from("stateDiagram-v2\n");
    let inv = trace.invariant.as_deref().unwrap_or("invariant");
    let last_idx = trace.steps.len().saturating_sub(1);
    for (idx, step) in trace.steps.iter().enumerate() {
        let node = format!("S{idx}");
        let summary = format_state_label(&step.state).replace('"', "'");
        let suffix = if idx == last_idx {
            format!(" [VIOLATES {inv}]")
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
    if !trace.steps.is_empty() {
        let _ = writeln!(out, "    S{last_idx} --> [*]");
    }
    out
}

fn sanitize_ident(raw: &str) -> String {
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

#[must_use]
pub fn render_regression_stub(trace: &CounterexampleTrace, lang: &str) -> String {
    let fn_name = format!(
        "test_formal_counterexample_{}",
        sanitize_ident(&trace.model)
    );
    let inv = trace.invariant.as_deref().unwrap_or("invariant");
    let mut out = String::new();
    if lang.eq_ignore_ascii_case("rust") {
        let _ = writeln!(out, "#[test]");
        let _ = writeln!(out, "fn {fn_name}() {{");
        let _ = writeln!(out, "    let trace: &[(&str, &str)] = &[");
        for step in &trace.steps {
            let label = format_state_label(&step.state).replace('"', "'");
            let _ = writeln!(out, "        (\"{}\", \"{label}\"),", step.action);
        }
        let _ = writeln!(out, "    ];");
        let _ = writeln!(out, "    assert!(!trace.is_empty());");
        let _ = writeln!(
            out,
            "    panic!(\"formal invariant '{inv}' violated at step {}\");",
            trace.steps.len().saturating_sub(1)
        );
        let _ = writeln!(out, "}}");
        return out;
    }
    let _ = writeln!(out, "def {fn_name}() -> None:");
    let _ = writeln!(out, "    trace = [");
    for step in &trace.steps {
        let label = format_state_label(&step.state).replace('"', "'");
        let _ = writeln!(out, "        (\"{}\", \"{label}\"),", step.action);
    }
    let _ = writeln!(out, "    ]");
    if let Some(seed) = trace.seed {
        let _ = writeln!(out, "    seed = {seed}");
        let _ = writeln!(out, "    assert seed >= 0");
    }
    let _ = writeln!(out, "    assert len(trace) == {}", trace.steps.len());
    let _ = writeln!(
        out,
        "    raise AssertionError(\"formal invariant '{inv}' violated at step {}\")",
        trace.steps.len().saturating_sub(1)
    );
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCheckResult {
    pub name: String,
    pub backend: String,
    pub passed: bool,
    pub cached: bool,
    pub cache_key: String,
    pub states_explored: usize,
    pub max_depth: usize,
    pub violated_invariant: Option<String>,
    pub detail: String,
    pub bite_verified: Option<bool>,
    pub trace: Option<CounterexampleTrace>,
}

impl ModelCheckResult {
    fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("name"), JsonValue::Str(self.name.clone())),
            (
                String::from("backend"),
                JsonValue::Str(self.backend.clone()),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("cached"), JsonValue::Bool(self.cached)),
            (
                String::from("cache_key"),
                JsonValue::Str(self.cache_key.clone()),
            ),
            (
                String::from("states_explored"),
                JsonValue::U64(self.states_explored as u64),
            ),
            (
                String::from("max_depth"),
                JsonValue::U64(self.max_depth as u64),
            ),
            (
                String::from("violated_invariant"),
                self.violated_invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
            (
                String::from("bite_verified"),
                self.bite_verified.map_or(JsonValue::Null, JsonValue::Bool),
            ),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalCheckReport {
    pub passed: bool,
    pub results: Vec<ModelCheckResult>,
}

impl FormalCheckReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let rows = self
            .results
            .iter()
            .map(ModelCheckResult::to_json_value)
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("results"), JsonValue::Array(rows)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet formal check: {status} (models={})",
            self.results.len()
        );
        for res in &self.results {
            let tag = if res.passed { "PASS" } else { "FAIL" };
            let cache_note = if res.cached { " [cached]" } else { "" };
            let _ = writeln!(
                out,
                "  [{tag}] {} ({}){cache_note}: {} (states={})",
                res.name, res.backend, res.detail, res.states_explored
            );
            if let Some(trace) = &res.trace {
                let chart = render_mermaid_statechart(trace);
                for line in chart.lines() {
                    let _ = writeln!(out, "    {line}");
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheRecord {
    name: String,
    backend: String,
    passed: bool,
    states_explored: usize,
    max_depth: usize,
    violated_invariant: Option<String>,
    detail: String,
}

fn load_cache(root: &Path) -> BTreeMap<String, CacheRecord> {
    let path = root.join(CACHE_PATH);
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(val) = parse_json(&text) else {
        return BTreeMap::new();
    };
    let Some(entries) = val.get("entries").and_then(JsonValue::as_object) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for (key, rec) in entries {
        let name = rec
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let backend = rec
            .get("backend")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let passed = rec
            .get("passed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let states_explored = rec
            .get("states_explored")
            .and_then(JsonValue::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let max_depth = rec
            .get("max_depth")
            .and_then(JsonValue::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let violated_invariant = rec
            .get("violated_invariant")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let detail = rec
            .get("detail")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        map.insert(
            key.clone(),
            CacheRecord {
                name,
                backend,
                passed,
                states_explored,
                max_depth,
                violated_invariant,
                detail,
            },
        );
    }
    map
}

fn save_cache(root: &Path, entries: &BTreeMap<String, CacheRecord>) -> Result<(), FormalError> {
    let path = root.join(CACHE_PATH);
    let cache_parent = path.parent().unwrap_or(root);
    fs::create_dir_all(cache_parent).map_err(|e| FormalError::Io(e.to_string()))?;
    let obj_fields = entries
        .iter()
        .map(|(k, rec)| {
            (
                k.clone(),
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(rec.name.clone())),
                    (String::from("backend"), JsonValue::Str(rec.backend.clone())),
                    (String::from("passed"), JsonValue::Bool(rec.passed)),
                    (
                        String::from("states_explored"),
                        JsonValue::U64(rec.states_explored as u64),
                    ),
                    (
                        String::from("max_depth"),
                        JsonValue::U64(rec.max_depth as u64),
                    ),
                    (
                        String::from("violated_invariant"),
                        rec.violated_invariant
                            .as_ref()
                            .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
                    ),
                    (String::from("detail"), JsonValue::Str(rec.detail.clone())),
                ]),
            )
        })
        .collect();
    let payload = JsonValue::Object(vec![
        (String::from("version"), JsonValue::U64(CACHE_VERSION)),
        (String::from("entries"), JsonValue::Object(obj_fields)),
    ])
    .to_json();
    fs::write(path, format!("{payload}\n")).map_err(|e| FormalError::Io(e.to_string()))
}

fn compute_cache_key(root: &Path, model: &ModelEntry, prover_cmd: &str) -> String {
    let mut material = String::new();
    let _ = writeln!(material, "name={}", model.name);
    let _ = writeln!(material, "backend={}", model.backend.as_str());
    let _ = writeln!(material, "prover_cmd={prover_cmd}");
    let _ = writeln!(material, "prover_version={}", model.prover_version);
    let _ = writeln!(material, "min_states={}", model.min_states);
    let _ = writeln!(material, "max_states={}", model.max_states);
    let _ = writeln!(material, "differential_cmd={}", model.differential_cmd);
    let _ = writeln!(
        material,
        "allowed_axioms={}",
        model.allowed_axioms.join(",")
    );
    let mut files = vec![model.spec.clone()];
    files.extend(model.mirrors.iter().cloned());
    files.sort();
    files.dedup();
    for rel in files {
        let bytes = fs::read(root.join(&rel)).unwrap_or_default();
        let _ = writeln!(material, "file:{rel}:{}", sha256_hex(&bytes));
    }
    sha256_hex(material.as_bytes())
}

fn extract_metric(stdout: &str, key: &str) -> Option<usize> {
    for token in stdout.split_whitespace() {
        if let Some(rest) = token.strip_prefix(&format!("{key}="))
            && let Ok(n) = rest
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<usize>()
        {
            return Some(n);
        }
    }
    None
}

fn is_tla_extension(spec_path: &str) -> bool {
    Path::new(spec_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tla"))
}

fn evaluate_external_prover(
    root: &Path,
    model_name: &str,
    prover_cmd: &str,
    executor: &dyn CommandExecutor,
) -> BfsOutcome {
    let out = executor.run_shell(prover_cmd, root);
    let states = extract_metric(&out.stdout, "states").unwrap_or(1);
    let depth = extract_metric(&out.stdout, "depth").unwrap_or(0);
    if out.exit_code == 0 {
        return BfsOutcome {
            passed: true,
            states_explored: states,
            max_depth: depth,
            violated_invariant: None,
            trace: None,
            detail: format!("external prover exited 0 (states={states})"),
        };
    }
    let trace = parse_trace_input(&out.stdout)
        .ok()
        .or_else(|| parse_tlc_trace(model_name, &out.stdout));
    let inv = trace
        .as_ref()
        .and_then(|t| t.invariant.clone())
        .or_else(|| Some(String::from("external_prover_failure")));
    BfsOutcome {
        passed: false,
        states_explored: states,
        max_depth: depth,
        violated_invariant: inv,
        trace,
        detail: format!("external prover failed (exit={})", out.exit_code),
    }
}

fn evaluate_dst_spec(spec_text: &str) -> Result<BfsOutcome, FormalError> {
    let parsed = parse_toml(spec_text).map_err(|e| FormalError::InvalidSpec(e.to_string()))?;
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

fn evaluate_single_model(
    root: &Path,
    model: &ModelEntry,
    spec_text: &str,
    prover_cmd: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    if !prover_cmd.trim().is_empty() {
        return Ok(evaluate_external_prover(
            root,
            &model.name,
            prover_cmd,
            executor,
        ));
    }

    match model.backend {
        FormalBackend::Lean => {
            let findings = scan_proof_text(spec_text, &model.allowed_axioms);
            if !findings.is_empty() {
                return Ok(BfsOutcome {
                    passed: false,
                    states_explored: 1,
                    max_depth: 0,
                    violated_invariant: Some(String::from("proof_soundness")),
                    trace: None,
                    detail: findings.join("; "),
                });
            }
            if !model.differential_cmd.trim().is_empty() {
                let diff = executor.run_shell(&model.differential_cmd, root);
                if diff.exit_code != 0 {
                    return Ok(BfsOutcome {
                        passed: false,
                        states_explored: 1,
                        max_depth: 0,
                        violated_invariant: Some(String::from("differential_check")),
                        trace: None,
                        detail: format!("differential check failed (exit={})", diff.exit_code),
                    });
                }
            }
            Ok(BfsOutcome {
                passed: true,
                states_explored: 1,
                max_depth: 0,
                violated_invariant: None,
                trace: None,
                detail: String::from("proof contains zero escapes and only approved axioms"),
            })
        }
        FormalBackend::Dst => evaluate_dst_spec(spec_text),
        FormalBackend::Tla
        | FormalBackend::Quint
        | FormalBackend::Bounded
        | FormalBackend::Stateful => {
            let spec = if is_tla_extension(&model.spec) {
                parse_tla_spec(spec_text, model.max_states)?
            } else {
                parse_toml_spec(spec_text, model.max_states)?
            };
            run_bfs_model_check(&model.name, &spec, model.min_states)
        }
    }
}

fn synthesize_fault_spec(model: &ModelEntry, spec_text: &str) -> String {
    match model.backend {
        FormalBackend::Lean => {
            format!("{spec_text}\ntheorem planted_bite_fault : True := by\n  sorry\n")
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOptions {
    pub manifest: PathBuf,
    pub model_filter: Option<String>,
    pub prover_cmd_override: Option<String>,
    pub no_cache: bool,
    pub prove_bite: bool,
}

#[allow(clippy::missing_errors_doc)]
pub fn run_formal_check(
    root: &Path,
    options: &CheckOptions,
    executor: &dyn CommandExecutor,
) -> Result<FormalCheckReport, FormalError> {
    let manifest = load_manifest(&options.manifest)?;
    let mut cache = load_cache(root);
    let mut cache_dirty = false;
    let mut results = Vec::new();
    let mut all_passed = true;

    for model in &manifest.models {
        if let Some(target) = &options.model_filter
            && model.name != *target
        {
            continue;
        }
        let effective_prover = options
            .prover_cmd_override
            .as_deref()
            .unwrap_or(model.prover_cmd.as_str());
        let cache_key = compute_cache_key(root, model, effective_prover);
        let spec_text = fs::read_to_string(root.join(&model.spec))
            .map_err(|e| FormalError::Io(format!("{}: {e}", model.spec)))?;

        let (mut outcome, cached) = if !options.no_cache
            && !options.prove_bite
            && let Some(hit) = cache.get(&cache_key)
        {
            (
                BfsOutcome {
                    passed: hit.passed,
                    states_explored: hit.states_explored,
                    max_depth: hit.max_depth,
                    violated_invariant: hit.violated_invariant.clone(),
                    trace: None,
                    detail: hit.detail.clone(),
                },
                true,
            )
        } else {
            let fresh = evaluate_single_model(root, model, &spec_text, effective_prover, executor)?;
            cache.insert(
                cache_key.clone(),
                CacheRecord {
                    name: model.name.clone(),
                    backend: String::from(model.backend.as_str()),
                    passed: fresh.passed,
                    states_explored: fresh.states_explored,
                    max_depth: fresh.max_depth,
                    violated_invariant: fresh.violated_invariant.clone(),
                    detail: fresh.detail.clone(),
                },
            );
            cache_dirty = true;
            (fresh, false)
        };

        let mut bite_verified = None;
        if options.prove_bite && outcome.passed {
            let fault_text = if model.planted_fault_spec.trim().is_empty() {
                synthesize_fault_spec(model, &spec_text)
            } else {
                fs::read_to_string(root.join(&model.planted_fault_spec))
                    .map_err(|e| FormalError::Io(format!("{}: {e}", model.planted_fault_spec)))?
            };
            let fault_out =
                evaluate_single_model(root, model, &fault_text, effective_prover, executor)?;
            if fault_out.passed {
                bite_verified = Some(false);
                outcome.passed = false;
                outcome.violated_invariant = Some(String::from("model_bite_failed"));
                outcome.detail = String::from(
                    "model bite failed: planted violation was not caught by formal check",
                );
            } else {
                bite_verified = Some(true);
            }
        }

        if !outcome.passed {
            all_passed = false;
        }
        results.push(ModelCheckResult {
            name: model.name.clone(),
            backend: String::from(model.backend.as_str()),
            passed: outcome.passed,
            cached,
            cache_key,
            states_explored: outcome.states_explored,
            max_depth: outcome.max_depth,
            violated_invariant: outcome.violated_invariant,
            detail: outcome.detail,
            bite_verified,
            trace: outcome.trace,
        });
    }

    if results.is_empty() {
        return Err(FormalError::InvalidManifest(String::from(
            "no matching model found in manifest",
        )));
    }
    if cache_dirty {
        save_cache(root, &cache)?;
    }
    Ok(FormalCheckReport {
        passed: all_passed,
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        CheckOptions, ExprValue, FormalBackend, FormalError, MANIFEST_PATH, eval_expr, init_formal,
        load_manifest, parse_manifest, parse_tla_spec, parse_toml_spec, parse_trace_input,
        render_mermaid_statechart, render_regression_stub, run_bfs_model_check, run_formal_check,
        scan_proof_text, write_first_trace,
    };

    struct StubExec {
        code: i32,
        stdout: String,
    }

    impl CommandExecutor for StubExec {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.stdout.clone(),
                stderr: String::new(),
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
            "ratchet-formal-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn opts(
        dir: &Path,
        model: Option<&str>,
        prover: Option<&str>,
        no_cache: bool,
        prove_bite: bool,
    ) -> CheckOptions {
        CheckOptions {
            manifest: dir.join(MANIFEST_PATH),
            model_filter: model.map(str::to_owned),
            prover_cmd_override: prover.map(str::to_owned),
            no_cache,
            prove_bite,
        }
    }

    #[test]
    fn backend_parsing_and_error_formatting_cover_all_variants()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(FormalBackend::parse("tla")?, FormalBackend::Tla);
        assert_eq!(
            FormalBackend::parse("state-machine-spec")?,
            FormalBackend::Tla
        );
        assert_eq!(FormalBackend::parse("quint")?, FormalBackend::Quint);
        assert_eq!(FormalBackend::parse("lean")?, FormalBackend::Lean);
        assert_eq!(FormalBackend::parse("theorem-proof")?, FormalBackend::Lean);
        assert_eq!(FormalBackend::parse("bounded")?, FormalBackend::Bounded);
        assert_eq!(FormalBackend::parse("stateful")?, FormalBackend::Stateful);
        assert_eq!(FormalBackend::parse("dst")?, FormalBackend::Dst);
        assert_eq!(FormalBackend::Tla.as_str(), "tla");
        assert_eq!(FormalBackend::Quint.as_str(), "quint");
        assert_eq!(FormalBackend::Lean.as_str(), "lean");
        assert_eq!(FormalBackend::Bounded.as_str(), "bounded");
        assert_eq!(FormalBackend::Stateful.as_str(), "stateful");
        assert_eq!(FormalBackend::Dst.as_str(), "dst");
        assert!(matches!(
            FormalBackend::parse("bogus"),
            Err(FormalError::InvalidBackend(_))
        ));

        for err in [
            FormalError::InvalidBackend(String::from("a")),
            FormalError::AlreadyExists(String::from("b")),
            FormalError::InvalidManifest(String::from("c")),
            FormalError::InvalidSpec(String::from("d")),
            FormalError::InvalidExpr(String::from("e")),
            FormalError::InvalidTrace(String::from("f")),
            FormalError::Io(String::from("g")),
        ] {
            assert_ne!(err.to_string(), "");
        }
        Ok(())
    }

    #[test]
    fn expression_evaluator_handles_all_operators_and_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut env = BTreeMap::new();
        env.insert(String::from("x"), ExprValue::Int(6));
        env.insert(String::from("y"), ExprValue::Int(2));
        env.insert(String::from("flag"), ExprValue::Bool(true));
        env.insert(String::from("mode"), ExprValue::Str(String::from("ready")));

        assert_eq!(
            eval_expr("(x + y) * 2 - 4 / 2 + x % 4", &env)?,
            ExprValue::Int(16)
        );
        assert_eq!(eval_expr("-y", &env)?, ExprValue::Int(-2));
        assert_eq!(
            eval_expr("x > y && y < x && x >= 6 && y <= 2", &env)?,
            ExprValue::Bool(true)
        );
        assert_eq!(
            eval_expr("mode == \"ready\" /\\ mode /= \"bad\"", &env)?,
            ExprValue::Bool(true)
        );
        assert_eq!(
            eval_expr(
                "flag == TRUE \\/ !flag || ~false && not false and true or false",
                &env
            )
            .ok(),
            Some(ExprValue::Bool(true))
        );
        assert_eq!(ExprValue::Str(String::from("hi")).display_str(), "hi");
        assert_eq!(eval_expr("x != y", &env)?, ExprValue::Bool(true));

        for bad in [
            "",
            "x +",
            "(x + 1",
            "x 1",
            "\"unterminated",
            "99999999999999999999999999",
            "@",
            "unknown_var",
            "x / 0",
            "x % 0",
            "flag + 1",
            "x && true",
        ] {
            assert!(eval_expr(bad, &env).is_err(), "expected err for {bad}");
        }
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn init_check_caching_and_prove_bite_work_across_backends()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("init-check");
        let exec = StubExec {
            code: 0,
            stdout: String::from("states=42 depth=3"),
        };

        assert!(init_formal(&dir, "tla", "  ", false).is_err());
        let report = init_formal(&dir, "tla", "mutex", false)?;
        assert!(report.format_text().contains("backend=tla"));
        assert!(report.to_json().contains("formal/mutex.toml"));
        assert!(matches!(
            init_formal(&dir, "tla", "mutex", false),
            Err(FormalError::AlreadyExists(_))
        ));
        fs::remove_file(dir.join(MANIFEST_PATH))?;
        assert!(matches!(
            init_formal(&dir, "tla", "mutex", false),
            Err(FormalError::AlreadyExists(_))
        ));
        let _ = init_formal(&dir, "tla", "mutex", true)?;

        let first = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(first.passed);
        assert!(!first.results[0].cached);
        assert!(first.results[0].states_explored >= 4);
        assert!(first.format_text().contains("PASS"));
        assert!(first.to_json().contains("\"cached\":false"));

        let second = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(second.passed);
        assert!(second.results[0].cached);
        assert!(second.format_text().contains("[cached]"));

        let bitten = run_formal_check(&dir, &opts(&dir, Some("mutex"), None, false, true), &exec)?;
        assert!(bitten.passed);
        assert_eq!(bitten.results[0].bite_verified, Some(true));
        assert!(
            run_formal_check(
                &dir,
                &opts(&dir, Some("missing"), None, false, false),
                &exec
            )
            .is_err()
        );

        let lean_dir = temp_dir("lean");
        let _ = init_formal(&lean_dir, "lean", "arith", false)?;
        let lean_ok =
            run_formal_check(&lean_dir, &opts(&lean_dir, None, None, false, true), &exec)?;
        assert!(lean_ok.passed);
        assert_eq!(lean_ok.results[0].bite_verified, Some(true));

        let dst_dir = temp_dir("dst-backend");
        let _ = init_formal(&dst_dir, "dst", "sim", false)?;
        let dst_ok = run_formal_check(&dst_dir, &opts(&dst_dir, None, None, false, true), &exec)?;
        assert!(dst_ok.passed);
        assert_eq!(dst_ok.results[0].bite_verified, Some(true));
        let sim_path = dst_dir.join("formal/sim.toml");
        fs::write(&sim_path, "scenario = \"all\"\nseeds = 2\n")?;
        let dst_ok_default =
            run_formal_check(&dst_dir, &opts(&dst_dir, None, None, true, true), &exec)?;
        assert!(dst_ok_default.passed);
        assert_eq!(exec.run_program("x", &[], &dir).exit_code, 0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&lean_dir);
        let _ = fs::remove_dir_all(&dst_dir);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn bfs_tla_proof_scanner_external_prover_and_trace_rendering()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("bfs-trace");
        let tla_text = "\
---- MODULE Counter ----
EXTENDS Naturals
VARIABLES n
\\* comment
LOCAL_HEADER
Init ==
  /\\ n = 0
Inc ==
  /\\ n < 3
  /\\ n' = n + 1
Next == Inc
InvSmall == n <= 1
====";
        let parsed_tla = parse_tla_spec(tla_text, 100)?;
        let res = run_bfs_model_check("counter", &parsed_tla, 1)?;
        assert!(!res.passed);
        assert_eq!(res.violated_invariant.as_deref(), Some("InvSmall"));
        let trace = res.trace.as_ref().ok_or("expected counterexample trace")?;
        let mermaid = render_mermaid_statechart(trace);
        assert!(mermaid.starts_with("stateDiagram-v2"));
        assert!(mermaid.contains("VIOLATES InvSmall"));
        let empty_trace = super::CounterexampleTrace {
            model: String::from("empty"),
            invariant: None,
            seed: None,
            steps: Vec::new(),
        };
        assert_eq!(render_mermaid_statechart(&empty_trace), "stateDiagram-v2\n");
        let py_stub = render_regression_stub(trace, "python");
        assert!(py_stub.contains("def test_formal_counterexample_counter"));
        let rs_stub = render_regression_stub(trace, "rust");
        assert!(rs_stub.contains("fn test_formal_counterexample_counter"));

        let parsed_back = parse_trace_input(&trace.to_json())?;
        assert_eq!(parsed_back.steps.len(), trace.steps.len());

        let tlc_out = "\
Error: Invariant Bounded is violated.
State 1: <Initial predicate>
/\\ x = 0
State 2: <Bump line 10>
/\\ x = 4
";
        let from_tlc = parse_trace_input(tlc_out)?;
        assert_eq!(from_tlc.invariant.as_deref(), Some("Bounded"));
        assert_eq!(from_tlc.steps.len(), 2);

        let quint_json = r#"{"states":[{"x":0},{"x":2}]}"#;
        let from_quint = parse_trace_input(quint_json)?;
        assert_eq!(from_quint.steps.len(), 2);
        assert_eq!(from_quint.steps[0].action, "Init");

        let non_obj_state = parse_trace_input(r#"{"steps":[{"action":"a","state":1}]}"#)?;
        assert_eq!(non_obj_state.steps[0].state.len(), 0);

        let seeded_raw = r#"{"model":"---","invariant":"inv","seed":7,"steps":[{"action":"a","state":{"k":"1"}}]}"#;
        let seeded = parse_trace_input(seeded_raw)?;
        assert!(render_regression_stub(&seeded, "python").contains("seed = 7"));
        assert!(render_regression_stub(&seeded, "python").contains("counterexample_model"));

        assert!(parse_trace_input("").is_err());
        assert!(parse_trace_input("{}").is_err());
        assert!(parse_trace_input(r#"{"steps":[]}"#).is_err());
        assert!(parse_trace_input("no states here").is_err());

        let init_viol_src =
            "[init]\nx = 5\nmode = \"bad\"\n[[invariant]]\nname = \"small\"\nexpr = \"x < 2\"\n";
        let init_viol = parse_toml_spec(init_viol_src, 10)?;
        assert!(!run_bfs_model_check("m", &init_viol, 1)?.passed);

        let min_fail_src = "[init]\nx = 0\n[[invariant]]\nname = \"ok\"\nexpr = \"x == 0\"\n";
        let min_fail = parse_toml_spec(min_fail_src, 10)?;
        let under = run_bfs_model_check("m", &min_fail, 5)?;
        assert!(!under.passed);
        assert_eq!(
            under.violated_invariant.as_deref(),
            Some("min_states_floor")
        );

        let capped_src = "max_states = 2\n[init]\nx = 0\n[[action]]\nname = \"\"\nguard = \"true\"\nupdates = [\"x = x + 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x >= 0\"\n";
        let capped = parse_toml_spec(capped_src, 2)?;
        assert_eq!(run_bfs_model_check("m", &capped, 1)?.states_explored, 2);

        let proof_clean = "-- sorry in comment\n/- admit\n in block -/\naxiom propext : Prop\n";
        assert_eq!(
            scan_proof_text(proof_clean, &[String::from("propext")]).len(),
            0
        );
        let proof_bad =
            "axiom unapproved : Prop\ntheorem t : True := by sorry\ntheorem u : True := by admit\n";
        assert_eq!(scan_proof_text(proof_bad, &[]).len(), 3);

        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(dir.join("formal/c.tla"), tla_text);
        let _ = fs::write(
            dir.join("formal/ok.tla"),
            tla_text.replace("n <= 1", "n <= 3"),
        );
        let _ = fs::write(dir.join("formal/p.proof"), proof_bad);
        let _ = fs::write(dir.join("formal/p_ok.proof"), proof_clean);
        let _ = fs::write(
            dir.join("formal/dst_bad.toml"),
            "scenario = \"clock-skew-bug\"\nseeds = 2\ninject_bug = true\n",
        );
        let manifest_text = "version = 1\n\
             [[model]]\nname = \"tla_bad\"\nbackend = \"tla\"\nspec = \"formal/c.tla\"\n\
             [[model]]\nname = \"tla_ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\nplanted_fault_spec = \"formal/ok.tla\"\n\
             [[model]]\nname = \"proof_bad\"\nbackend = \"lean\"\nspec = \"formal/p.proof\"\n\
             [[model]]\nname = \"proof_diff\"\nbackend = \"lean\"\nspec = \"formal/p_ok.proof\"\nallowed_axioms = [\"propext\"]\ndifferential_cmd = \"check-diff\"\n\
             [[model]]\nname = \"dst_bad\"\nbackend = \"dst\"\nspec = \"formal/dst_bad.toml\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), manifest_text);

        let fail_exec = StubExec {
            code: 1,
            stdout: tlc_out.to_owned(),
        };
        let report = run_formal_check(&dir, &opts(&dir, None, None, true, true), &fail_exec)?;
        assert!(!report.passed);
        assert!(report.format_text().contains("stateDiagram-v2"));
        let trace_file = dir.join("out/trace.json");
        assert!(write_first_trace(&report, &trace_file)?);
        assert!(trace_file.is_file());

        let ok_exec = StubExec {
            code: 0,
            stdout: String::from("states=99 depth=4"),
        };
        let diff_cfg = opts(&dir, Some("proof_diff"), None, true, false);
        let ok_diff = run_formal_check(&dir, &diff_cfg, &ok_exec)?;
        assert!(ok_diff.passed);

        let ext_cfg = opts(&dir, Some("tla_ok"), Some("my-prover"), true, false);
        let ext_ok = run_formal_check(&dir, &ext_cfg, &ok_exec)?;
        assert!(ext_ok.passed);
        assert_eq!(ext_ok.results[0].states_explored, 99);
        assert!(!write_first_trace(&ext_ok, &dir.join("out/none.json"))?);

        let ext_fail = run_formal_check(&dir, &ext_cfg, &fail_exec)?;
        assert!(!ext_fail.passed);
        assert!(ext_fail.results[0].trace.is_some());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn manifest_and_spec_validation_errors_are_covered() -> Result<(), Box<dyn std::error::Error>> {
        for bad_manifest in [
            "not = [",
            "version = 1\n",
            "model = []\n",
            "model = [1]\n",
            "[[model]]\nbackend = \"tla\"\nspec = \"a\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nmirrors = \"bad\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nmirrors = [1]\n",
        ] {
            assert!(
                parse_manifest(bad_manifest).is_err(),
                "expected err for {bad_manifest}"
            );
        }
        assert!(load_manifest(Path::new("/nonexistent/formal/manifest.toml")).is_err());

        for bad_toml in [
            "not = [",
            "max_states = 1\n",
            "[init]\nx = [1]\n",
            "action = [1]\n[init]\nx = 0\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [\"bad\"]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [\" = 1\"]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "invariant = [1]\n[init]\nx = 0\n",
            "[init]\nx = 0\n[[invariant]]\nname = \"i\"\nexpr = \"\"\n",
            "[init]\nx = 0\n",
        ] {
            assert!(
                parse_toml_spec(bad_toml, 10).is_err(),
                "expected err for {bad_toml}"
            );
        }
        for bad_tla in [
            "Next == A\n",
            "Init == x = 0\n",
            "Init == x = 0\nNext == Missing\n",
            "Init == x = 0\nA == x' = 1\nNext == A\n",
        ] {
            assert!(
                parse_tla_spec(bad_tla, 10).is_err(),
                "expected err for {bad_tla}"
            );
        }
        let dir = temp_dir("cache-corrupt");
        let _ = fs::create_dir_all(dir.join(".ratchet"));
        let _ = fs::write(dir.join(".ratchet/formal-cache.json"), "{bad");
        let _ = init_formal(&dir, "tla", "ok", false)?;
        let exec = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let checked = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(checked.passed);
        let _ = fs::write(dir.join(".ratchet/formal-cache.json"), "{}");
        let checked_empty_cache =
            run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(checked_empty_cache.passed);
        let blocker = dir.join("blocker");
        let _ = fs::write(&blocker, "x");
        assert!(write_first_trace(&checked, &blocker.join("x.json")).is_ok());

        let tla_spec = "Init == x = 0\nA == x' = 0\nNext == A\nInv == x = 0\n";
        let _ = fs::write(dir.join("formal/ok.tla"), tla_spec);
        let m_ok =
            "version = 1\n[[model]]\nname = \"ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), m_ok);
        let tla_bite = run_formal_check(&dir, &opts(&dir, None, None, true, true), &exec)?;
        assert!(tla_bite.passed);

        let _ = fs::write(
            dir.join("formal/fail.tla"),
            "Init == x = 0\nA == x' = 1\nNext == A\nInv == x = 0\n",
        );
        let m_fail = "version = 1\n[[model]]\nname = \"fail\"\nbackend = \"tla\"\nspec = \"formal/fail.tla\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), m_fail);
        let tla_fail = run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec)?;
        assert!(write_first_trace(&tla_fail, &blocker.join("t.json")).is_err());
        assert!(write_first_trace(&tla_fail, &dir).is_err());
        assert!(write_first_trace(&tla_fail, Path::new("")).is_err());
        assert!(tla_fail.to_json().contains("\"passed\":false"));

        assert!(parse_trace_input("{bad json").is_err());
        assert!(parse_toml_spec("[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [1]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n", 10).is_err());

        let plain_fail = StubExec {
            code: 1,
            stdout: String::from("prover crashed"),
        };
        let o_plain = opts(&dir, None, Some("crash-prover"), true, false);
        let plain_res = run_formal_check(&dir, &o_plain, &plain_fail)?;
        assert!(!plain_res.passed);
        assert!(plain_res.to_json().contains("external_prover_failure"));

        let _ = fs::write(dir.join("formal/bad_dst.toml"), "not = [");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/bad_dst.toml\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(dir.join("formal/bad_dst.toml"), "scenario = \"bogus\"\n");
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"m\"\nbackend = \"tla\"\nspec = \"formal/no_such.toml\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\nplanted_fault_spec = \"formal/no_fault.tla\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, true), &exec).is_err());

        let io_dir = temp_dir("formal-io-err");
        let _ = fs::write(io_dir.join("formal"), "file-blocker");
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_file(io_dir.join("formal"));
        let _ = fs::create_dir_all(io_dir.join("formal/manifest.toml"));
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_dir_all(io_dir.join("formal/manifest.toml"));
        let _ = fs::create_dir_all(io_dir.join("formal/x.toml"));
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_dir_all(io_dir.join("formal/x.toml"));
        let _ = init_formal(&io_dir, "tla", "x", true)?;
        let _ = fs::write(io_dir.join(".ratchet"), "file-blocker");
        assert!(run_formal_check(&io_dir, &opts(&io_dir, None, None, true, false), &exec).is_err());
        let _ = fs::remove_file(io_dir.join(".ratchet"));
        let _ = fs::create_dir_all(io_dir.join(".ratchet/formal-cache.json"));
        assert!(run_formal_check(&io_dir, &opts(&io_dir, None, None, true, false), &exec).is_err());
        let _ = fs::remove_dir_all(&io_dir);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
