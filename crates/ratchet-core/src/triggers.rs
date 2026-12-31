use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::config::glob_matches;
use crate::json::JsonValue;

pub const BINDING_REL: &str = "docs/process/binding.md";
const TRIGGERS_HEADING: &str = "## Triggers";
const GATES_HEADING: &str = "## Gates";
const SHOWN_INSTANCES: usize = 5;

const IGNORED_WALK_DIRS: [&str; 7] = [
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    ".ratchet",
    "dist",
];

pub const KNOWN_CODE_KINDS: [&str; 22] = [
    "source",
    "entry-point",
    "listener",
    "outbound-call",
    "config-read",
    "stored-format",
    "public-interface",
    "untrusted-input",
    "user-interface",
    "container",
    "dependency",
    "concurrency",
    "doc-example",
    "flag",
    "layer",
    "formal-model",
    "state-machine",
    "scheduled-work",
    "access-control",
    "exact-quantity",
    "auth",
    "money",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerKind {
    pub name: String,
    pub paths: Vec<String>,
    pub pattern: Option<String>,
    pub never: String,
}

impl TriggerKind {
    #[must_use]
    pub fn matches_path(&self, path: &str) -> bool {
        self.paths.iter().any(|glob| glob_matches(glob, path))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingGateRow {
    pub question: String,
    pub tool: String,
    pub tier: String,
    pub threshold_source: String,
    pub command: String,
}

impl BindingGateRow {
    #[must_use]
    pub fn gate(&self) -> &str {
        let mut parts = self.command.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("just"), Some(recipe)) => recipe,
            (Some(first), _) => self.command.split_whitespace().last().unwrap_or(first),
            (None, _) => "",
        }
    }

    #[must_use]
    pub fn later_trigger(&self) -> Option<&str> {
        let stripped = self.tool.trim().trim_matches('`').trim();
        stripped.strip_prefix("later:").map(str::trim)
    }

    #[must_use]
    pub fn is_none(&self) -> bool {
        let stripped = self.tool.trim().trim_matches('`').trim();
        stripped == "none"
            || stripped.starts_with("none:")
            || stripped.starts_with("none ")
            || stripped.starts_with("none,")
            || stripped.starts_with("none;")
            || stripped.starts_with("none-")
    }

    #[must_use]
    pub fn is_shipped(&self) -> bool {
        let trimmed = self.tool.trim();
        if trimmed.starts_with("`ratchet` plugin `") && trimmed.ends_with('`') {
            return true;
        }
        let mut saw_part = false;
        for part in trimmed.split(" and ") {
            let p = part.trim();
            let Some(inner) = p.strip_prefix('`').and_then(|s| s.strip_suffix('`')) else {
                return false;
            };
            if inner.contains('`') || !is_shipped_cli_command(inner.trim()) {
                return false;
            }
            saw_part = true;
        }
        saw_part
    }

    #[must_use]
    pub fn is_bound(&self) -> bool {
        !self.tool.trim().is_empty()
            && !self.is_none()
            && self.later_trigger().is_none()
            && !self.is_shipped()
    }
}

const SHIPPED_CLI_PREFIXES: [&str; 8] = [
    "ratchet gate ",
    "ratchet conformance",
    "ratchet triggers",
    "ratchet bite",
    "ratchet plugin-pin",
    "ratchet documents",
    "ratchet quality ",
    "ratchet ci ",
];

fn is_shipped_cli_command(cmd: &str) -> bool {
    SHIPPED_CLI_PREFIXES
        .iter()
        .any(|prefix| cmd.starts_with(prefix))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerMatch {
    pub name: String,
    pub count: usize,
    pub never: String,
    pub instances: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedTrigger {
    pub question: String,
    pub trigger: String,
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggersReport {
    pub source: String,
    pub kinds: Vec<TriggerMatch>,
    pub owed: Vec<OwedTrigger>,
    pub problems: Vec<String>,
}

impl TriggersReport {
    #[must_use]
    pub fn fired_code_kinds(&self) -> BTreeSet<String> {
        self.kinds
            .iter()
            .filter(|k| k.count > 0)
            .map(|k| k.name.clone())
            .collect()
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let kinds = self
            .kinds
            .iter()
            .map(|k| {
                JsonValue::Object(vec![
                    (String::from("name"), JsonValue::Str(k.name.clone())),
                    (String::from("count"), JsonValue::U64(k.count as u64)),
                    (String::from("fired"), JsonValue::Bool(k.count > 0)),
                    (String::from("never"), JsonValue::Str(k.never.clone())),
                    (
                        String::from("instances"),
                        JsonValue::Array(
                            k.instances
                                .iter()
                                .take(SHOWN_INSTANCES)
                                .cloned()
                                .map(JsonValue::Str)
                                .collect(),
                        ),
                    ),
                ])
            })
            .collect();
        let owed = self
            .owed
            .iter()
            .map(|o| {
                JsonValue::Object(vec![
                    (String::from("question"), JsonValue::Str(o.question.clone())),
                    (String::from("trigger"), JsonValue::Str(o.trigger.clone())),
                    (String::from("name"), JsonValue::Str(o.name.clone())),
                    (String::from("count"), JsonValue::U64(o.count as u64)),
                ])
            })
            .collect();
        let problems = self.problems.iter().cloned().map(JsonValue::Str).collect();
        JsonValue::Object(vec![
            (String::from("source"), JsonValue::Str(self.source.clone())),
            (String::from("kinds"), JsonValue::Array(kinds)),
            (String::from("owed"), JsonValue::Array(owed)),
            (String::from("problems"), JsonValue::Array(problems)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_count_text(&self) -> String {
        let mut out = String::new();
        for problem in &self.problems {
            let _ = writeln!(out, "triggers: {problem}");
        }
        for kind in &self.kinds {
            if !kind.never.is_empty() {
                let _ = writeln!(out, "{}: none: {}", kind.name, kind.never);
            } else if kind.instances.is_empty() {
                let _ = writeln!(out, "{}: 0", kind.name);
            } else {
                let _ = writeln!(
                    out,
                    "{}: {} ({})",
                    kind.name,
                    kind.count,
                    format_listing(&kind.instances)
                );
            }
        }
        out
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = self.format_count_text();
        for owed in &self.owed {
            let _ = writeln!(
                out,
                "owed: {} (trigger: {}, {}={})",
                owed.question, owed.trigger, owed.name, owed.count
            );
        }
        out
    }
}

#[must_use]
pub fn format_listing(items: &[String]) -> String {
    let shown: Vec<&str> = items
        .iter()
        .take(SHOWN_INSTANCES)
        .map(String::as_str)
        .collect();
    if items.len() > SHOWN_INSTANCES {
        format!(
            "{} and {} more",
            shown.join(", "),
            items.len() - SHOWN_INSTANCES
        )
    } else {
        shown.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerExpr {
    Always,
    Code(String),
    Life(String),
    And(Vec<Self>),
    Or(Vec<Self>),
}

/// Parse a Ratchet boolean trigger expression supporting `and`, `or`, parentheses, `always`,
/// `code:<kind>`, and `life:<event>`.
///
/// # Errors
/// Returns a descriptive error string when the expression is empty, malformed, or has unbalanced
/// parentheses.
pub fn parse_trigger_expr(input: &str) -> Result<TriggerExpr, String> {
    let tokens = tokenize_trigger_expr(input)?;
    if tokens.is_empty() {
        return Err(String::from("empty trigger expression"));
    }
    let mut pos = 0;
    let expr = parse_or_expr(&tokens, &mut pos)?;
    if pos != tokens.len() {
        return Err(format!(
            "unexpected token '{}' in trigger expression",
            tokens[pos]
        ));
    }
    Ok(expr)
}

fn tokenize_trigger_expr(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in input.chars() {
        if ch == '(' || ch == ')' {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            tokens.push(ch.to_string());
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.iter().any(|t| t.contains('`')) {
        return Err(String::from("unexpected backtick in trigger expression"));
    }
    Ok(tokens)
}

fn parse_or_expr(tokens: &[String], pos: &mut usize) -> Result<TriggerExpr, String> {
    let mut items = vec![parse_and_expr(tokens, pos)?];
    while *pos < tokens.len() && tokens[*pos] == "or" {
        *pos += 1;
        items.push(parse_and_expr(tokens, pos)?);
    }
    if items.len() == 1 {
        Ok(items.remove(0))
    } else {
        Ok(TriggerExpr::Or(items))
    }
}

fn parse_and_expr(tokens: &[String], pos: &mut usize) -> Result<TriggerExpr, String> {
    let mut items = vec![parse_primary_expr(tokens, pos)?];
    while *pos < tokens.len() && tokens[*pos] == "and" {
        *pos += 1;
        items.push(parse_primary_expr(tokens, pos)?);
    }
    if items.len() == 1 {
        Ok(items.remove(0))
    } else {
        Ok(TriggerExpr::And(items))
    }
}

fn parse_primary_expr(tokens: &[String], pos: &mut usize) -> Result<TriggerExpr, String> {
    let Some(tok) = tokens.get(*pos) else {
        return Err(String::from("unexpected end of trigger expression"));
    };
    if tok == "(" {
        *pos += 1;
        let inner = parse_or_expr(tokens, pos)?;
        if tokens.get(*pos).map(String::as_str) != Some(")") {
            return Err(String::from("unclosed '(' in trigger expression"));
        }
        *pos += 1;
        return Ok(inner);
    }
    *pos += 1;
    if tok == "always" {
        return Ok(TriggerExpr::Always);
    }
    if let Some(kind) = tok.strip_prefix("code:")
        && !kind.is_empty()
    {
        return Ok(TriggerExpr::Code(kind.to_owned()));
    }
    if let Some(event) = tok.strip_prefix("life:")
        && !event.is_empty()
    {
        return Ok(TriggerExpr::Life(event.to_owned()));
    }
    Err(format!("invalid trigger term '{tok}'"))
}

#[must_use]
pub fn eval_trigger_expr(
    expr: &TriggerExpr,
    fired_code: &BTreeSet<String>,
    life_events: &BTreeSet<String>,
) -> bool {
    match expr {
        TriggerExpr::Always => true,
        TriggerExpr::Code(kind) => fired_code.contains(kind),
        TriggerExpr::Life(event) => life_events.contains(event),
        TriggerExpr::And(items) => items
            .iter()
            .all(|item| eval_trigger_expr(item, fired_code, life_events)),
        TriggerExpr::Or(items) => items
            .iter()
            .any(|item| eval_trigger_expr(item, fired_code, life_events)),
    }
}

#[must_use]
pub fn trigger_code_kinds(expr: &TriggerExpr) -> Vec<String> {
    let mut out = Vec::new();
    collect_code_kinds(expr, &mut out);
    out
}

fn collect_code_kinds(expr: &TriggerExpr, out: &mut Vec<String>) {
    match expr {
        TriggerExpr::Code(kind) => {
            if !out.contains(kind) {
                out.push(kind.clone());
            }
        }
        TriggerExpr::And(items) | TriggerExpr::Or(items) => {
            for item in items {
                collect_code_kinds(item, out);
            }
        }
        TriggerExpr::Always | TriggerExpr::Life(_) => {}
    }
}

fn first_matched_term(
    expr: &TriggerExpr,
    fired_code: &BTreeSet<String>,
    life_events: &BTreeSet<String>,
) -> Option<(String, bool)> {
    match expr {
        TriggerExpr::Always => None,
        TriggerExpr::Code(kind) => fired_code.contains(kind).then(|| (kind.clone(), true)),
        TriggerExpr::Life(event) => life_events.contains(event).then(|| (event.clone(), false)),
        TriggerExpr::And(items) => {
            for item in items {
                if let Some((name, true)) = first_matched_term(item, fired_code, life_events) {
                    return Some((name, true));
                }
            }
            items
                .iter()
                .find_map(|item| first_matched_term(item, fired_code, life_events))
        }
        TriggerExpr::Or(items) => items
            .iter()
            .find_map(|item| first_matched_term(item, fired_code, life_events)),
    }
}

#[derive(Debug, Clone)]
enum CharMatcher {
    Any,
    Literal(char),
    Digit,
    Word,
    Space,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        digits: bool,
        words: bool,
        spaces: bool,
    },
}

impl CharMatcher {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Literal(expected) => ch == *expected,
            Self::Digit => ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::Space => ch.is_whitespace(),
            Self::Class {
                negated,
                ranges,
                digits,
                words,
                spaces,
            } => {
                let hit = ranges.iter().any(|(lo, hi)| ch >= *lo && ch <= *hi)
                    || (*digits && ch.is_ascii_digit())
                    || (*words && (ch.is_ascii_alphanumeric() || ch == '_'))
                    || (*spaces && ch.is_whitespace());
                if *negated { !hit } else { hit }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Char(CharMatcher),
    Split(usize),
    Jump,
    StartAnchor,
    EndAnchor,
    WordBoundary,
    Match,
}

#[derive(Debug, Clone)]
struct Instr {
    op: Op,
    out: usize,
}

#[derive(Debug, Clone)]
pub struct Regex {
    instrs: Vec<Instr>,
    start: usize,
}

impl Regex {
    /// Compile a regular expression supporting alternation, groups, non-capturing groups,
    /// anchors (`^`, `$`, `\b`), character classes, escapes (`\d`, `\w`, `\s`, `\xHH`),
    /// and quantifiers (`*`, `+`, `?`, `{n}`, `{n,}`, `{n,m}`).
    ///
    /// # Errors
    /// Returns an error string on invalid regex syntax.
    pub fn compile(pattern: &str) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = RegexParser {
            chars: &chars,
            pos: 0,
            instrs: Vec::new(),
        };
        let (start, end) = parser.parse_alt()?;
        if parser.pos != chars.len() {
            return Err(format!(
                "unexpected '{}' at offset {} in regex",
                chars[parser.pos], parser.pos
            ));
        }
        let accept = parser.emit(Op::Match, PLACEHOLDER);
        parser.patch(end, accept);
        Ok(Self {
            instrs: parser.instrs,
            start,
        })
    }

    #[must_use]
    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let n = self.instrs.len();
        let mut current = Vec::new();
        let mut next = Vec::new();
        let mut seen = vec![0usize; n];
        let mut epoch = 1usize;

        self.add_state(self.start, &chars, 0, &mut current, &mut seen, epoch);
        if current
            .iter()
            .any(|&pc| matches!(self.instrs[pc].op, Op::Match))
        {
            return true;
        }
        for (offset, &ch) in chars.iter().enumerate() {
            next.clear();
            epoch += 1;
            for &pc in &current {
                let instr = &self.instrs[pc];
                if let Op::Char(ref matcher) = instr.op
                    && matcher.matches(ch)
                {
                    self.add_state(instr.out, &chars, offset + 1, &mut next, &mut seen, epoch);
                }
            }
            self.add_state(self.start, &chars, offset + 1, &mut next, &mut seen, epoch);
            if next
                .iter()
                .any(|&pc| matches!(self.instrs[pc].op, Op::Match))
            {
                return true;
            }
            std::mem::swap(&mut current, &mut next);
        }
        false
    }

    fn add_state(
        &self,
        pc: usize,
        chars: &[char],
        idx: usize,
        out: &mut Vec<usize>,
        seen: &mut [usize],
        epoch: usize,
    ) {
        if seen[pc] == epoch {
            return;
        }
        seen[pc] = epoch;
        let instr = &self.instrs[pc];
        match instr.op {
            Op::Split(a) => {
                self.add_state(a, chars, idx, out, seen, epoch);
                self.add_state(instr.out, chars, idx, out, seen, epoch);
            }
            Op::Jump => {
                self.add_state(instr.out, chars, idx, out, seen, epoch);
            }
            Op::StartAnchor => {
                if idx == 0 {
                    self.add_state(instr.out, chars, idx, out, seen, epoch);
                }
            }
            Op::EndAnchor => {
                if idx == chars.len() {
                    self.add_state(instr.out, chars, idx, out, seen, epoch);
                }
            }
            Op::WordBoundary => {
                let left = idx > 0 && is_word_char(chars[idx - 1]);
                let right = idx < chars.len() && is_word_char(chars[idx]);
                if left != right {
                    self.add_state(instr.out, chars, idx, out, seen, epoch);
                }
            }
            Op::Char(_) | Op::Match => out.push(pc),
        }
    }
}

const fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    instrs: Vec<Instr>,
}

const PLACEHOLDER: usize = usize::MAX;

impl RegexParser<'_> {
    fn emit(&mut self, op: Op, out: usize) -> usize {
        let id = self.instrs.len();
        self.instrs.push(Instr { op, out });
        id
    }

    fn patch(&mut self, mut list: Vec<usize>, target: usize) {
        for pc in list.drain(..) {
            self.instrs[pc].out = target;
        }
    }

    fn parse_alt(&mut self) -> Result<(usize, Vec<usize>), String> {
        let (mut start, mut ends) = self.parse_concat()?;
        while self.peek() == Some('|') {
            self.pos += 1;
            let (rhs_start, rhs_ends) = self.parse_concat()?;
            let split = self.emit(Op::Split(start), rhs_start);
            start = split;
            ends.extend(rhs_ends);
        }
        Ok((start, ends))
    }

    fn parse_concat(&mut self) -> Result<(usize, Vec<usize>), String> {
        let mut head: Option<(usize, Vec<usize>)> = None;
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            let atom = self.parse_quantified()?;
            head = Some(match head {
                None => atom,
                Some((start, ends)) => {
                    self.patch(ends, atom.0);
                    (start, atom.1)
                }
            });
        }
        Ok(if let Some(frag) = head {
            frag
        } else {
            let noop = self.emit(Op::Jump, PLACEHOLDER);
            (noop, vec![noop])
        })
    }

    fn parse_quantified(&mut self) -> Result<(usize, Vec<usize>), String> {
        let atom_start = self.pos;
        let frag = self.parse_atom()?;
        let Some(q) = self.peek() else {
            return Ok(frag);
        };
        match q {
            '*' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let split = self.emit(Op::Split(frag.0), PLACEHOLDER);
                self.patch(frag.1, split);
                Ok((split, vec![split]))
            }
            '+' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let split = self.emit(Op::Split(frag.0), PLACEHOLDER);
                self.patch(frag.1, split);
                Ok((frag.0, vec![split]))
            }
            '?' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let split = self.emit(Op::Split(frag.0), PLACEHOLDER);
                let mut ends = frag.1;
                ends.push(split);
                Ok((split, ends))
            }
            '{' => {
                let atom_end = self.pos;
                let Some((min_rep, max_rep)) = self.try_parse_braces() else {
                    return Ok(frag);
                };
                self.apply_braces(atom_start, atom_end, frag, min_rep, max_rep)
            }
            _ => Ok(frag),
        }
    }

    fn apply_braces(
        &mut self,
        atom_start: usize,
        atom_end: usize,
        first_frag: (usize, Vec<usize>),
        min_rep: usize,
        max_rep: Option<usize>,
    ) -> Result<(usize, Vec<usize>), String> {
        let saved_pos = self.pos;
        let mut head: Option<(usize, Vec<usize>)> = None;
        let mut first = Some(first_frag);
        for _ in 0..min_rep {
            let next_frag = if let Some(f) = first.take() {
                f
            } else {
                self.reparse_atom(atom_start, atom_end)?
            };
            head = Some(match head {
                None => next_frag,
                Some((s, e)) => {
                    self.patch(e, next_frag.0);
                    (s, next_frag.1)
                }
            });
        }
        if let Some(max_n) = max_rep {
            for _ in min_rep..max_n {
                let next_frag = if let Some(f) = first.take() {
                    f
                } else {
                    self.reparse_atom(atom_start, atom_end)?
                };
                let split = self.emit(Op::Split(next_frag.0), PLACEHOLDER);
                let mut ends = next_frag.1;
                ends.push(split);
                head = Some(match head {
                    None => (split, ends),
                    Some((s, e)) => {
                        self.patch(e, split);
                        (s, ends)
                    }
                });
            }
        } else {
            let next_frag = if let Some(f) = first.take() {
                f
            } else {
                self.reparse_atom(atom_start, atom_end)?
            };
            let split = self.emit(Op::Split(next_frag.0), PLACEHOLDER);
            self.patch(next_frag.1, split);
            head = Some(match head {
                None => (split, vec![split]),
                Some((s, e)) => {
                    self.patch(e, split);
                    (s, vec![split])
                }
            });
        }
        self.pos = saved_pos;
        Ok(if let Some(h) = head {
            h
        } else {
            let noop = self.emit(Op::Jump, PLACEHOLDER);
            (noop, vec![noop])
        })
    }

    fn reparse_atom(&mut self, start: usize, end: usize) -> Result<(usize, Vec<usize>), String> {
        let saved = self.pos;
        self.pos = start;
        let frag = self.parse_atom()?;
        debug_assert_eq!(self.pos, end);
        self.pos = saved;
        Ok(frag)
    }

    fn try_parse_braces(&mut self) -> Option<(usize, Option<usize>)> {
        let saved = self.pos;
        self.pos += 1;
        let min_str = self.take_digits();
        let Ok(min_rep) = min_str.parse::<usize>() else {
            self.pos = saved;
            return None;
        };
        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some((min_rep, Some(min_rep)))
            }
            Some(',') => {
                self.pos += 1;
                let max_str = self.take_digits();
                if self.peek() != Some('}') {
                    self.pos = saved;
                    return None;
                }
                self.pos += 1;
                if max_str.is_empty() {
                    Some((min_rep, None))
                } else {
                    let max_rep = max_str.parse::<usize>().ok().filter(|&m| m >= min_rep);
                    if max_rep.is_none() {
                        self.pos = saved;
                    }
                    max_rep.map(|m| (min_rep, Some(m)))
                }
            }
            _ => {
                self.pos = saved;
                None
            }
        }
    }

    fn take_digits(&mut self) -> String {
        let mut s = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                s.push(ch);
                self.pos += 1;
            } else {
                break;
            }
        }
        s
    }

    fn parse_atom(&mut self) -> Result<(usize, Vec<usize>), String> {
        let ch = self.chars[self.pos];
        match ch {
            '(' => {
                self.pos += 1;
                if self.peek() == Some('?') && self.chars.get(self.pos + 1) == Some(&':') {
                    self.pos += 2;
                }
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return Err(String::from("unclosed '(' in regex"));
                }
                self.pos += 1;
                Ok(inner)
            }
            '[' => self.parse_class(),
            '^' => {
                self.pos += 1;
                let pc = self.emit(Op::StartAnchor, PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            '$' => {
                self.pos += 1;
                let pc = self.emit(Op::EndAnchor, PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            '.' => {
                self.pos += 1;
                let pc = self.emit(Op::Char(CharMatcher::Any), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{ch}'")),
            lit => {
                self.pos += 1;
                let pc = self.emit(Op::Char(CharMatcher::Literal(lit)), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
        }
    }

    fn parse_escape(&mut self) -> Result<(usize, Vec<usize>), String> {
        self.pos += 1;
        let Some(esc) = self.peek() else {
            return Err(String::from("trailing backslash in regex"));
        };
        self.pos += 1;
        match esc {
            'b' => {
                let pc = self.emit(Op::WordBoundary, PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            'd' => {
                let pc = self.emit(Op::Char(CharMatcher::Digit), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            'w' => {
                let pc = self.emit(Op::Char(CharMatcher::Word), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            's' => {
                let pc = self.emit(Op::Char(CharMatcher::Space), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            'x' => {
                let ch = self.parse_hex_escape()?;
                let pc = self.emit(Op::Char(CharMatcher::Literal(ch)), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            't' => {
                let pc = self.emit(Op::Char(CharMatcher::Literal('\t')), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            'n' => {
                let pc = self.emit(Op::Char(CharMatcher::Literal('\n')), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
            other => {
                let pc = self.emit(Op::Char(CharMatcher::Literal(other)), PLACEHOLDER);
                Ok((pc, vec![pc]))
            }
        }
    }

    fn parse_hex_escape(&mut self) -> Result<char, String> {
        let Some(&h1) = self.chars.get(self.pos) else {
            return Err(String::from("incomplete \\x escape in regex"));
        };
        let Some(&h2) = self.chars.get(self.pos + 1) else {
            return Err(String::from("incomplete \\x escape in regex"));
        };
        self.pos += 2;
        let hex: String = [h1, h2].into_iter().collect();
        let byte = u8::from_str_radix(&hex, 16)
            .map_err(|_| format!("invalid \\x{hex} escape in regex"))?;
        Ok(char::from(byte))
    }

    fn parse_class(&mut self) -> Result<(usize, Vec<usize>), String> {
        self.pos += 1;
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        let mut digits = false;
        let mut words = false;
        let mut spaces = false;
        let mut first = true;
        while let Some(ch) = self.peek() {
            if ch == ']' && !first {
                self.pos += 1;
                let pc = self.emit(
                    Op::Char(CharMatcher::Class {
                        negated,
                        ranges,
                        digits,
                        words,
                        spaces,
                    }),
                    PLACEHOLDER,
                );
                return Ok((pc, vec![pc]));
            }
            first = false;
            if ch == '\\' {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err(String::from("unterminated character class in regex"));
                };
                self.pos += 1;
                match esc {
                    'd' => digits = true,
                    'w' => words = true,
                    's' => spaces = true,
                    't' => ranges.push(('\t', '\t')),
                    'n' => ranges.push(('\n', '\n')),
                    'x' => {
                        let c = self.parse_hex_escape()?;
                        ranges.push((c, c));
                    }
                    other => ranges.push((other, other)),
                }
                continue;
            }
            self.pos += 1;
            if self.peek() == Some('-')
                && self.chars.get(self.pos + 1).is_some_and(|&end| end != ']')
            {
                self.pos += 1;
                let end_ch = self.chars[self.pos];
                self.pos += 1;
                ranges.push((ch, end_ch));
            } else {
                ranges.push((ch, ch));
            }
        }
        Err(String::from("unterminated character class in regex"))
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
}

#[must_use]
pub fn unwrap_cell(cell: &str) -> String {
    let trimmed = cell.trim();
    if let Some(inner) = trimmed
        .strip_prefix("``")
        .and_then(|s| s.strip_suffix("``"))
    {
        return inner.trim().to_owned();
    }
    trimmed
        .strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or(trimmed)
        .trim()
        .to_owned()
}

fn split_unescaped_pipes(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut prev_slash = false;
    for ch in inner.chars() {
        if ch == '|' && !prev_slash {
            cells.push(cur.trim().to_owned());
            cur.clear();
        } else {
            cur.push(ch);
        }
        prev_slash = ch == '\\' && !prev_slash;
    }
    cells.push(cur.trim().to_owned());
    cells
}

fn is_separator_row(cells: &[String]) -> bool {
    let joined: String = cells.iter().map(String::as_str).collect();
    !joined.is_empty() && joined.chars().all(|c| c == '-' || c == ':' || c == ' ')
}

#[must_use]
pub fn extract_markdown_section(text: &str, heading: &str) -> Option<String> {
    let mut in_section = false;
    let mut body = Vec::new();
    for line in text.lines() {
        let stripped = line.split("<!--").next().unwrap_or(line).trim_end();
        if !in_section {
            if stripped == heading {
                in_section = true;
            }
            continue;
        }
        if line.starts_with("## ") {
            break;
        }
        body.push(line);
    }
    in_section.then(|| body.join("\n"))
}

#[must_use]
pub fn parse_markdown_table_rows(section_body: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut saw_header = false;
    for raw in section_body.lines() {
        let trimmed = raw.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells = split_unescaped_pipes(trimmed);
        if is_separator_row(&cells) {
            continue;
        }
        if !saw_header {
            saw_header = true;
            continue;
        }
        rows.push(cells);
    }
    rows
}

#[must_use]
pub fn parse_triggers_table(binding_text: &str) -> (Vec<TriggerKind>, Vec<String>) {
    let Some(section) = extract_markdown_section(binding_text, TRIGGERS_HEADING) else {
        return (Vec::new(), Vec::new());
    };
    let mut kinds = Vec::new();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for row in parse_markdown_table_rows(&section) {
        let name = row.first().map_or_else(String::new, |s| unwrap_cell(s));
        let raw_paths_cell = row.get(1).map_or("", String::as_str).trim();
        let paths_cell = unwrap_cell(raw_paths_cell);
        let pattern_cell = row
            .get(2)
            .map_or_else(String::new, |s| unwrap_cell(s).replace("\\|", "|"));
        if !seen.insert(name.clone()) {
            problems.push(format!("the Triggers table names '{name}' twice"));
            continue;
        }
        let lower_paths = paths_cell.to_ascii_lowercase();
        if lower_paths.starts_with("none:") {
            let reason = paths_cell[5..].trim().to_owned();
            kinds.push(TriggerKind {
                name,
                paths: Vec::new(),
                pattern: None,
                never: reason,
            });
            continue;
        }
        if raw_paths_cell.is_empty() {
            problems.push(format!(
                "Triggers row '{name}' has no Paths: write globs, or `none: <reason>`"
            ));
            continue;
        }
        let paths: Vec<String> = raw_paths_cell
            .split(',')
            .map(unwrap_cell)
            .filter(|s| !s.is_empty())
            .collect();
        let pattern = if pattern_cell.is_empty() {
            None
        } else if let Err(err) = Regex::compile(&pattern_cell) {
            problems.push(format!(
                "Triggers row '{name}' has a Pattern that is not a regex: {err}"
            ));
            continue;
        } else {
            Some(pattern_cell)
        };
        kinds.push(TriggerKind {
            name,
            paths,
            pattern,
            never: String::new(),
        });
    }
    (kinds, problems)
}

#[must_use]
pub fn parse_life_events(binding_text: &str) -> BTreeSet<String> {
    let mut events = BTreeSet::new();
    for line in binding_text.lines() {
        if let Some(rest) = line.strip_prefix("- Life events:") {
            for item in rest.split(',') {
                let cleaned = item.trim().trim_matches('`').trim();
                if !cleaned.is_empty() && cleaned != "none" {
                    events.insert(cleaned.to_owned());
                }
            }
        }
    }
    events
}

#[must_use]
pub fn parse_binding_gate_rows(binding_text: &str) -> Vec<BindingGateRow> {
    let Some(section) = extract_markdown_section(binding_text, GATES_HEADING) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for cells in parse_markdown_table_rows(&section) {
        if cells.len() < 5 {
            continue;
        }
        let command = extract_first_backtick(&cells[4]).unwrap_or_default();
        rows.push(BindingGateRow {
            question: cells[0].clone(),
            tool: cells[1].clone(),
            tier: cells[2].clone(),
            threshold_source: cells[3].clone(),
            command,
        });
    }
    rows
}

fn extract_first_backtick(text: &str) -> Option<String> {
    let start = text.find('`')?;
    let rest = &text[start + 1..];
    let end = rest.find('`')?;
    Some(rest[..end].to_owned())
}

const DEFAULT_TRIGGER_DEFS: [(&str, &[&str], Option<&str>); 22] = [
    (
        "source",
        &[
            "src/**/*.rs",
            "src/**/*.py",
            "src/**/*.ts",
            "src/**/*.tsx",
            "src/**/*.js",
            "src/**/*.go",
            "crates/**/*.rs",
            "scripts/**/*.py",
            "hooks/**/*.py",
        ],
        None,
    ),
    (
        "entry-point",
        &["src/**/*", "crates/**/src/**/*.rs", "scripts/**/*.py"],
        Some(r"fn main\(|def main\(|axum::routing::|app\.(get|post|put|delete)\("),
    ),
    (
        "listener",
        &["src/**/*", "crates/**/src/**/*.rs"],
        Some(r"TcpListener::bind\(|axum::serve\(|UnixListener::bind\(|listen\("),
    ),
    (
        "outbound-call",
        &[
            "Cargo.toml",
            "crates/*/Cargo.toml",
            "package.json",
            "pyproject.toml",
            "src/**/*",
            "crates/**/src/**/*.rs",
            "scripts/**/*.py",
        ],
        Some(
            r"reqwest|hyper|ureq|axios|httpx|aiohttp|urllib\.request|http\.client|\bfetch\(|http\.Get",
        ),
    ),
    (
        "config-read",
        &["src/**/*", "crates/**/src/**/*.rs", "scripts/**/*.py"],
        Some(r"std::env::(?:var|vars|var_os)|os\.environ|process\.env"),
    ),
    (
        "stored-format",
        &[
            "db/migrations/**/*.sql",
            "migrations/**/*.sql",
            "schema/**/*.sql",
        ],
        None,
    ),
    (
        "public-interface",
        &[
            "contracts/**/*.json",
            "contracts/**/*.yaml",
            "openapi*.yaml",
            "openapi*.json",
        ],
        None,
    ),
    (
        "untrusted-input",
        &[
            "src/**/*parse*",
            "crates/**/src/**/*parse*",
            "crates/**/src/**/*json*",
            "crates/**/src/**/*toml*",
        ],
        None,
    ),
    (
        "user-interface",
        &[
            "src/**/*.tsx",
            "src/**/*.jsx",
            "web/**/*.tsx",
            "app/**/*.tsx",
        ],
        None,
    ),
    (
        "container",
        &[
            "Dockerfile*",
            "docker-compose*.yml",
            "k8s/**/*.yaml",
            "helm/**/*.yaml",
        ],
        None,
    ),
    (
        "dependency",
        &[
            "Cargo.toml",
            "crates/*/Cargo.toml",
            "package.json",
            "pyproject.toml",
        ],
        Some(r#"\[(?:workspace\.)?dependencies\]|dependencies\s*=|"dependencies""#),
    ),
    (
        "concurrency",
        &["src/**/*", "crates/**/src/**/*.rs", "scripts/**/*.py"],
        Some(r"std::thread::spawn|tokio::spawn|Mutex::new|RwLock::new|ThreadPoolExecutor"),
    ),
    ("doc-example", &["docs/examples/**/*.md"], None),
    ("flag", &["flags.toml"], Some(r"^\[\[flag\]\]")),
    ("layer", &[BINDING_REL], Some(r"^\| [a-zA-Z0-9_-]+ \| `")),
    (
        "formal-model",
        &["formal/**/*.tla", "formal/**/*.als", "formal/**/*.lean"],
        None,
    ),
    (
        "state-machine",
        &["src/**/*", "crates/**/src/**/*.rs"],
        Some(r"enum\s+[A-Za-z0-9_]*State\b"),
    ),
    (
        "scheduled-work",
        &[
            "src/**/sched*",
            "src/**/scheduler/**",
            "crates/**/src/**/sched*",
            "crates/**/src/**/scheduler/**",
            "src/**/cron*",
            "crates/**/src/**/jobs/**",
        ],
        None,
    ),
    (
        "access-control",
        &[
            "src/**/auth*",
            "src/**/auth/**",
            "crates/**/src/**/auth*",
            "crates/**/src/**/auth/**",
            "src/**/policy*",
            "crates/**/src/**/policy*",
        ],
        None,
    ),
    (
        "exact-quantity",
        &["src/**/*", "crates/**/src/**/*.rs"],
        Some(r"Decimal\b|FixedDecimal\b|Money\b|minor_units\b"),
    ),
    (
        "auth",
        &[
            "src/**/auth*",
            "src/**/auth/**",
            "crates/**/src/**/auth*",
            "crates/**/src/**/auth/**",
            "src/**/session*",
            "crates/**/src/**/session*",
        ],
        None,
    ),
    (
        "money",
        &[
            "src/**/billing*",
            "src/**/billing/**",
            "src/**/payment*",
            "src/**/payment/**",
            "src/**/ledger*",
            "crates/**/src/**/ledger*",
        ],
        None,
    ),
];

#[must_use]
pub fn default_trigger_kinds() -> Vec<TriggerKind> {
    DEFAULT_TRIGGER_DEFS
        .into_iter()
        .map(|(name, paths, pat)| TriggerKind {
            name: String::from(name),
            paths: paths.iter().map(|p| String::from(*p)).collect(),
            pattern: pat.map(String::from),
            never: String::new(),
        })
        .collect()
}

#[must_use]
pub fn list_tracked_files(root: &Path) -> Vec<String> {
    if root.join(".git").exists()
        && let Ok(output) = Command::new("git")
            .args(["-C", &root.to_string_lossy(), "ls-files", "-z"])
            .output()
        && output.status.success()
    {
        let mut files: Vec<String> = output
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|rel| root.join(rel).is_file())
            .map(String::from)
            .collect();
        files.sort();
        return files;
    }
    let mut files = Vec::new();
    walk_files(root, root, &mut files);
    files.sort();
    files
}

fn walk_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if !IGNORED_WALK_DIRS.contains(&name) {
                walk_files(root, &path, out);
            }
        } else if path.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

#[must_use]
pub fn scan_kinds(root: &Path, kinds: &[TriggerKind], tracked: &[String]) -> Vec<TriggerMatch> {
    let mut file_cache: BTreeMap<String, String> = BTreeMap::new();
    let mut results = Vec::with_capacity(kinds.len());
    for kind in kinds {
        if !kind.never.is_empty() {
            results.push(TriggerMatch {
                name: kind.name.clone(),
                count: 0,
                never: kind.never.clone(),
                instances: Vec::new(),
            });
            continue;
        }
        let matched: Vec<String> = tracked
            .iter()
            .filter(|path| kind.matches_path(path))
            .cloned()
            .collect();
        let instances = match &kind.pattern {
            None => matched,
            Some(pat) => match Regex::compile(pat) {
                Err(_) => Vec::new(),
                Ok(regex) => {
                    let mut hits = Vec::new();
                    for path in matched {
                        let content = file_cache.entry(path.clone()).or_insert_with(|| {
                            fs::read_to_string(root.join(&path)).unwrap_or_default()
                        });
                        for (idx, line) in content.lines().enumerate() {
                            if regex.is_match(line) {
                                hits.push(format!("{path}:{}", idx + 1));
                            }
                        }
                    }
                    hits
                }
            },
        };
        let count = instances.len();
        results.push(TriggerMatch {
            name: kind.name.clone(),
            count,
            never: String::new(),
            instances,
        });
    }
    results
}

#[must_use]
pub fn compute_owed_triggers(
    gate_rows: &[BindingGateRow],
    matches: &[TriggerMatch],
    life_events: &BTreeSet<String>,
) -> Vec<OwedTrigger> {
    compute_owed_triggers_for_lifecycle(gate_rows, matches, life_events, "draft")
}

#[must_use]
pub fn compute_owed_triggers_for_lifecycle(
    gate_rows: &[BindingGateRow],
    matches: &[TriggerMatch],
    life_events: &BTreeSet<String>,
    lifecycle: &str,
) -> Vec<OwedTrigger> {
    let counts: BTreeMap<&str, usize> =
        matches.iter().map(|m| (m.name.as_str(), m.count)).collect();
    let fired_code: BTreeSet<String> = matches
        .iter()
        .filter(|m| m.count > 0)
        .map(|m| m.name.clone())
        .collect();
    let pre_launch = crate::application_types::is_pre_launch_draft(lifecycle, life_events);
    let mut owed = Vec::new();
    for row in gate_rows {
        let Some(raw_trigger) = row.later_trigger() else {
            continue;
        };
        let effective = if pre_launch && row.question == crate::application_types::ROLLS_BACK_SAFELY
        {
            "life:deployed and code:stored-format"
        } else {
            raw_trigger
        };
        let Ok(expr) = parse_trigger_expr(effective) else {
            continue;
        };
        if !eval_trigger_expr(&expr, &fired_code, life_events) {
            continue;
        }
        if let Some((name, is_code)) = first_matched_term(&expr, &fired_code, life_events) {
            let count = if is_code {
                counts.get(name.as_str()).copied().unwrap_or(0)
            } else {
                0
            };
            owed.push(OwedTrigger {
                question: row.question.clone(),
                trigger: effective.to_owned(),
                name,
                count,
            });
        }
    }
    owed
}

fn unix_secs_to_iso_date(secs: u64) -> String {
    let z = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

fn is_container_recipe_file(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower == "dockerfile"
        || lower.starts_with("dockerfile.")
        || lower.ends_with(".dockerfile")
        || lower == "containerfile"
        || lower.starts_with("containerfile.")
        || lower.ends_with(".containerfile")
}

fn is_deployment_file(rel: &str, pre_launch_draft: bool) -> bool {
    let segments: Vec<&str> = rel.split('/').collect();
    let file_name = segments.last().copied().unwrap_or("");
    if is_container_recipe_file(file_name) {
        return false;
    }
    let has_deploy_dir = segments[..segments.len().saturating_sub(1)]
        .iter()
        .any(|seg| matches!(*seg, "deploy" | "k8s" | "helm"));
    if has_deploy_dir {
        return true;
    }
    if matches!(
        file_name,
        "fly.toml" | "render.yaml" | "railway.toml" | "vercel.json" | "netlify.toml"
    ) {
        return true;
    }
    !pre_launch_draft && matches!(file_name, "docker-compose.yml" | "docker-compose.yaml")
}

fn read_project_lifecycle(root: &Path) -> String {
    let Ok(text) = fs::read_to_string(root.join(crate::config::CONFIG_FILENAME)) else {
        return String::from("draft");
    };
    let Ok(parsed) = crate::toml::parse_toml(&text) else {
        return String::from("draft");
    };
    parsed
        .get("project")
        .and_then(|p| p.get("lifecycle"))
        .and_then(crate::toml::TomlValue::as_str)
        .unwrap_or("draft")
        .to_owned()
}

fn latest_declined_deployed_date(root: &Path) -> Option<String> {
    let raw = fs::read_to_string(root.join(".ratchet/events.tsv")).ok()?;
    let mut latest: Option<String> = None;
    for line in raw.lines() {
        let cells: Vec<&str> = line.split('\t').collect();
        if cells.len() >= 4
            && is_iso_date(cells[0].trim())
            && matches!(cells[1].trim(), "life:deployed" | "deployed")
            && cells[3].trim().eq_ignore_ascii_case("declined")
        {
            let date = cells[0].trim().to_owned();
            if latest.as_ref().is_none_or(|prev| date > *prev) {
                latest = Some(date);
            }
        }
    }
    latest
}

fn file_last_modified_date(root: &Path, rel: &str) -> Option<String> {
    if root.join(".git").exists()
        && let Ok(output) = Command::new("git")
            .args([
                "-C",
                &root.to_string_lossy(),
                "log",
                "-n",
                "1",
                "--format=%cs",
                "--",
                rel,
            ])
            .output()
        && output.status.success()
    {
        let date = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if is_iso_date(&date) {
            return Some(date);
        }
    }
    let mtime = fs::metadata(root.join(rel)).ok()?.modified().ok()?;
    let secs = mtime.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(unix_secs_to_iso_date(secs))
}

fn check_declined_deployed_reevaluation(
    root: &Path,
    tracked: &[String],
    life_events: &BTreeSet<String>,
    lifecycle: &str,
    problems: &mut Vec<String>,
    owed: &mut Vec<OwedTrigger>,
) {
    if life_events.contains("deployed") {
        return;
    }
    let Some(declined_date) = latest_declined_deployed_date(root) else {
        return;
    };
    let pre_launch = crate::application_types::is_pre_launch_draft(lifecycle, life_events);
    let newer: Vec<String> = tracked
        .iter()
        .filter(|rel| is_deployment_file(rel, pre_launch))
        .filter(|rel| {
            file_last_modified_date(root, rel).is_some_and(|d| d.as_str() > declined_date.as_str())
        })
        .cloned()
        .collect();
    if !newer.is_empty() {
        problems.push(format!(
            "life:deployed was declined on {declined_date}, but deployment files were added or modified since then ({}); re-evaluate life:deployed",
            format_listing(&newer)
        ));
        owed.push(OwedTrigger {
            question: String::from("re-evaluate life:deployed"),
            trigger: String::from("life:deployed"),
            name: String::from("deployed"),
            count: newer.len(),
        });
    }
}

const OUTBOUND_PACKAGES: [&str; 6] = ["reqwest", "hyper", "ureq", "axios", "httpx", "aiohttp"];
const OUTBOUND_GATE_RECIPES: [&str; 4] = [
    "dependency-faults",
    "double-parity",
    "ssrf-refusal",
    "fail-closed",
];

fn extract_binding_test_globs(binding_text: &str) -> Vec<String> {
    let Some(section) = extract_markdown_section(binding_text, "## Test paths") else {
        return Vec::new();
    };
    let mut globs = Vec::new();
    for line in section.lines() {
        let trimmed = line.trim();
        if (trimmed.starts_with("- Tests:") || trimmed.starts_with("- Generated:"))
            && !trimmed.contains('<')
        {
            for (idx, seg) in trimmed.split('`').enumerate() {
                if idx % 2 == 1 {
                    let item = seg.trim();
                    if !item.is_empty() && !item.starts_with("none:") {
                        globs.push(item.to_owned());
                    }
                }
            }
        }
    }
    globs
}

fn is_non_product_source_path(path: &str, test_globs: &[String]) -> bool {
    if test_globs.iter().any(|g| glob_matches(g, path)) {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    for seg in lower.split('/') {
        if matches!(
            seg,
            "tests" | "test" | "__tests__" | "benches" | "examples" | "fixtures" | "evals"
        ) {
            return true;
        }
    }
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    file_name.starts_with("test_")
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_test.go")
        || file_name.ends_with("_test.py")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
}

fn scan_cargo_toml_outbound(path: &str, content: &str, hits: &mut Vec<String>) {
    let mut in_prod_deps = false;
    for (idx, raw) in content.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let sec_trim = sec.trim();
            let is_non_prod =
                sec_trim.contains("dev-dependencies") || sec_trim.contains("build-dependencies");
            in_prod_deps = !is_non_prod && sec_trim.contains("dependencies");
            if in_prod_deps
                && let Some((_, pkg)) = sec_trim.rsplit_once('.')
                && OUTBOUND_PACKAGES.contains(&pkg.trim())
            {
                hits.push(format!("{path}:{}", idx + 1));
            }
            continue;
        }
        if in_prod_deps && let Some((lhs, _)) = line.split_once('=') {
            let key = lhs
                .trim()
                .split('.')
                .next()
                .unwrap_or("")
                .trim_matches('"')
                .trim_matches('\'');
            if OUTBOUND_PACKAGES.contains(&key) {
                hits.push(format!("{path}:{}", idx + 1));
            }
        }
    }
}

fn find_line_containing(content: &str, needle: &str) -> usize {
    content
        .lines()
        .position(|l| l.contains(needle))
        .map_or(1, |idx| idx + 1)
}

fn scan_package_json_outbound(path: &str, content: &str, hits: &mut Vec<String>) {
    let Ok(parsed) = crate::json::parse_json(content) else {
        return;
    };
    for field in ["dependencies", "peerDependencies"] {
        let Some(entries) = parsed.get(field).and_then(JsonValue::as_object) else {
            continue;
        };
        for (pkg, _) in entries {
            if OUTBOUND_PACKAGES.contains(&pkg.as_str()) {
                let lineno = find_line_containing(content, &format!("\"{pkg}\""));
                hits.push(format!("{path}:{lineno}"));
            }
        }
    }
}

fn dep_spec_package_name(spec: &str) -> &str {
    let end = spec
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .unwrap_or(spec.len());
    &spec[..end]
}

fn scan_pyproject_outbound(path: &str, content: &str, hits: &mut Vec<String>) {
    let Ok(parsed) = crate::toml::parse_toml(content) else {
        return;
    };
    if let Some(deps) = parsed
        .get("project")
        .and_then(|p| p.get("dependencies"))
        .and_then(crate::toml::TomlValue::as_array)
    {
        for spec in deps.iter().filter_map(crate::toml::TomlValue::as_str) {
            let pkg = dep_spec_package_name(spec.trim());
            if OUTBOUND_PACKAGES.contains(&pkg) {
                let lineno = find_line_containing(content, pkg);
                hits.push(format!("{path}:{lineno}"));
            }
        }
    }
    if let Some(poetry_deps) = parsed
        .get("tool")
        .and_then(|t| t.get("poetry"))
        .and_then(|p| p.get("dependencies"))
        .and_then(crate::toml::TomlValue::as_table)
    {
        for pkg in poetry_deps.keys() {
            if OUTBOUND_PACKAGES.contains(&pkg.as_str()) {
                let lineno = find_line_containing(content, pkg);
                hits.push(format!("{path}:{lineno}"));
            }
        }
    }
}

fn strip_line_strings_and_comments(ext: &str, line: &str) -> String {
    let bytes = line.as_bytes();
    let is_py = ext == "py";
    let is_rs = ext == "rs";
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if is_rs && b == b'\'' {
            if let Some(end) = crate::gates::rust_char_literal_end(line, i) {
                i = end;
                out.push(' ');
            } else {
                out.push('\'');
                i += 1;
            }
        } else if matches!(b, b'"' | b'`') || (!is_rs && b == b'\'') {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
        } else if (is_py && b == b'#') || (!is_py && b == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            break;
        } else if !is_py && b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
        } else {
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn has_word_token(cleaned: &str, token: &str) -> bool {
    let bytes = cleaned.as_bytes();
    let n = token.len();
    let mut start = 0;
    while let Some(rel) = cleaned[start..].find(token) {
        let idx = start + rel;
        let before_ok = idx == 0 || !is_word_char(bytes[idx - 1] as char);
        let after_idx = idx + n;
        let after_ok = after_idx == bytes.len() || !is_word_char(bytes[after_idx] as char);
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn line_has_outbound_usage(ext: &str, raw_line: &str) -> bool {
    let trimmed = raw_line.trim();
    let is_py = ext == "py";
    if trimmed.is_empty()
        || (is_py && trimmed.starts_with('#'))
        || (!is_py && trimmed.starts_with("//"))
    {
        return false;
    }
    if (trimmed.starts_with("import ") || trimmed.contains("require("))
        && (trimmed.contains("\"axios\"") || trimmed.contains("'axios'"))
    {
        return true;
    }
    let cleaned = strip_line_strings_and_comments(ext, raw_line);
    if OUTBOUND_PACKAGES
        .iter()
        .any(|pkg| has_word_token(&cleaned, pkg))
    {
        return true;
    }
    if has_word_token(&cleaned, "http.Get")
        || has_word_token(&cleaned, "urllib.request")
        || has_word_token(&cleaned, "http.client")
    {
        return true;
    }
    let bytes = cleaned.as_bytes();
    let mut start = 0;
    while let Some(rel) = cleaned[start..].find("fetch(") {
        let idx = start + rel;
        if idx == 0 || (!is_word_char(bytes[idx - 1] as char) && bytes[idx - 1] != b'.') {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn scan_source_file_outbound(path: &str, ext: &str, content: &str, hits: &mut Vec<String>) {
    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        let trimmed = lines[idx].trim();
        if ext == "rs" && trimmed.starts_with("#[cfg(test)]") {
            let after_cfg = trimmed.trim_start_matches("#[cfg(test)]").trim();
            let mod_pos = if after_cfg.starts_with("mod ") || after_cfg.starts_with("pub mod ") {
                Some((idx, after_cfg))
            } else {
                lines
                    .iter()
                    .enumerate()
                    .skip(idx + 1)
                    .map(|(j, l)| (j, l.trim()))
                    .find(|(_, l)| !l.is_empty() && !l.starts_with("#["))
                    .filter(|(_, l)| l.starts_with("mod ") || l.starts_with("pub mod "))
            };
            if let Some((mod_idx, mod_line)) = mod_pos {
                if strip_line_strings_and_comments(ext, mod_line)
                    .trim()
                    .ends_with(';')
                {
                    idx = mod_idx + 1;
                    continue;
                }
                let mut depth: i32 = 0;
                let mut saw_brace = false;
                idx = mod_idx;
                while idx < lines.len() {
                    let cleaned = strip_line_strings_and_comments(ext, lines[idx]);
                    for ch in cleaned.chars() {
                        if ch == '{' {
                            depth += 1;
                            saw_brace = true;
                        } else if ch == '}' {
                            depth -= 1;
                        }
                    }
                    idx += 1;
                    if saw_brace && depth <= 0 {
                        break;
                    }
                }
                continue;
            }
        }
        if line_has_outbound_usage(ext, lines[idx]) {
            hits.push(format!("{path}:{}", idx + 1));
        }
        idx += 1;
    }
}

#[must_use]
pub fn find_outbound_call_evidence(
    root: &Path,
    binding_text: &str,
    tracked: &[String],
) -> Vec<String> {
    let test_globs = extract_binding_test_globs(binding_text);
    let mut hits = Vec::new();
    for path in tracked {
        let file_name = path.rsplit('/').next().unwrap_or(path);
        match file_name {
            "Cargo.toml" => {
                if let Ok(content) = fs::read_to_string(root.join(path)) {
                    scan_cargo_toml_outbound(path, &content, &mut hits);
                }
                continue;
            }
            "package.json" => {
                if let Ok(content) = fs::read_to_string(root.join(path)) {
                    scan_package_json_outbound(path, &content, &mut hits);
                }
                continue;
            }
            "pyproject.toml" => {
                if let Ok(content) = fs::read_to_string(root.join(path)) {
                    scan_pyproject_outbound(path, &content, &mut hits);
                }
                continue;
            }
            _ => {}
        }
        if is_non_product_source_path(path, &test_globs) {
            continue;
        }
        let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(
            ext,
            "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "go"
        ) {
            continue;
        }
        if let Ok(content) = fs::read_to_string(root.join(path)) {
            scan_source_file_outbound(path, ext, &content, &mut hits);
        }
    }
    hits.sort();
    hits.dedup();
    hits
}

#[must_use]
pub fn unbound_outbound_call_rows(binding_text: &str) -> Vec<BindingGateRow> {
    parse_binding_gate_rows(binding_text)
        .into_iter()
        .filter(|row| {
            let Some(trig) = row.later_trigger() else {
                return false;
            };
            trig == "code:outbound-call"
                || (trig.contains("code:outbound-call")
                    && OUTBOUND_GATE_RECIPES.contains(&row.gate()))
        })
        .collect()
}

fn apply_outbound_call_trigger(
    evidence: &[String],
    matches: &mut Vec<TriggerMatch>,
    problems: &mut Vec<String>,
) {
    if evidence.is_empty() {
        return;
    }
    if let Some(existing) = matches.iter_mut().find(|m| m.name == "outbound-call") {
        if !existing.never.is_empty() {
            problems.push(format!(
                "Triggers row 'outbound-call' declares `none: {}`, but outbound HTTP/network client usage exists ({})",
                existing.never,
                format_listing(evidence)
            ));
            existing.never.clear();
        }
        let mut merged: BTreeSet<String> = existing.instances.iter().cloned().collect();
        merged.extend(evidence.iter().cloned());
        existing.instances = merged.into_iter().collect();
        existing.count = existing.instances.len();
    } else {
        matches.push(TriggerMatch {
            name: String::from("outbound-call"),
            count: evidence.len(),
            never: String::new(),
            instances: evidence.to_vec(),
        });
    }
}

fn is_ui_surface_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("tests/")
        || lower.starts_with("test/")
        || lower.starts_with("e2e/")
        || lower.starts_with("cypress/")
        || lower.starts_with("playwright/")
        || lower.contains("/tests/")
        || lower.contains("/e2e/")
    {
        return false;
    }
    Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext, "html" | "htm" | "tsx" | "jsx" | "vue" | "svelte"))
}

fn find_browser_e2e_evidence(root: &Path, tracked: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    for path in tracked {
        let lower = path.to_ascii_lowercase();
        let is_e2e_path = lower.starts_with("tests/e2e/")
            || lower.starts_with("e2e/")
            || lower.contains("/tests/e2e/")
            || lower.contains("/e2e/")
            || lower.contains("playwright")
            || lower.contains("cypress");
        if is_e2e_path {
            hits.push(path.clone());
            continue;
        }
        let file_name = Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if matches!(file_name, "package.json" | "pyproject.toml")
            && let Ok(content) = fs::read_to_string(root.join(path))
        {
            let content_lower = content.to_ascii_lowercase();
            if content_lower.contains("playwright") || content_lower.contains("cypress") {
                hits.push(path.clone());
            }
        }
    }
    hits
}

fn apply_ui_e2e_trigger(root: &Path, tracked: &[String], matches: &mut Vec<TriggerMatch>) {
    let ui_files: Vec<String> = tracked
        .iter()
        .filter(|p| is_ui_surface_file(p))
        .cloned()
        .collect();
    if ui_files.is_empty() {
        return;
    }
    let e2e_files = find_browser_e2e_evidence(root, tracked);
    if e2e_files.is_empty() {
        return;
    }
    let mut merged = BTreeSet::new();
    if let Some(existing) = matches.iter_mut().find(|m| m.name == "user-interface") {
        if !existing.never.is_empty() {
            return;
        }
        merged.extend(existing.instances.iter().cloned());
        merged.extend(ui_files);
        merged.extend(e2e_files);
        existing.instances = merged.into_iter().collect();
        existing.count = existing.instances.len();
    } else {
        merged.extend(ui_files);
        merged.extend(e2e_files);
        let instances: Vec<String> = merged.into_iter().collect();
        let count = instances.len();
        matches.push(TriggerMatch {
            name: String::from("user-interface"),
            count,
            never: String::new(),
            instances,
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerJudgeOutcome {
    pub passed: bool,
    pub lines: Vec<String>,
}

impl TriggerJudgeOutcome {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

fn git_raw_triggers(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn tracked_files_at_ref(root: &Path, rev: &str) -> Vec<String> {
    let raw =
        git_raw_triggers(root, &["ls-tree", "-r", "--name-only", "-z", rev]).unwrap_or_default();
    let mut files: Vec<String> = raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    files.sort();
    files
}

fn scan_kinds_at_ref(root: &Path, kinds: &[TriggerKind], rev: &str) -> Vec<TriggerMatch> {
    let tracked = tracked_files_at_ref(root, rev);
    let mut file_cache: BTreeMap<String, String> = BTreeMap::new();
    let mut results = Vec::with_capacity(kinds.len());
    for kind in kinds {
        if !kind.never.is_empty() {
            results.push(TriggerMatch {
                name: kind.name.clone(),
                count: 0,
                never: kind.never.clone(),
                instances: Vec::new(),
            });
            continue;
        }
        let matched: Vec<String> = tracked
            .iter()
            .filter(|path| kind.matches_path(path))
            .cloned()
            .collect();
        let instances = match &kind.pattern {
            None => matched,
            Some(pat) => match Regex::compile(pat) {
                Err(_) => Vec::new(),
                Ok(regex) => {
                    let mut hits = Vec::new();
                    for path in matched {
                        let content = file_cache.entry(path.clone()).or_insert_with(|| {
                            let spec = format!("{rev}:{path}");
                            git_raw_triggers(root, &["show", &spec]).unwrap_or_default()
                        });
                        for (idx, line) in content.lines().enumerate() {
                            if regex.is_match(line) {
                                hits.push(format!("{path}:{}", idx + 1));
                            }
                        }
                    }
                    hits
                }
            },
        };
        let count = instances.len();
        results.push(TriggerMatch {
            name: kind.name.clone(),
            count,
            never: String::new(),
            instances,
        });
    }
    results
}

fn held_before(root: &Path, base: &str, kind: &TriggerKind) -> Option<String> {
    let raw = git_raw_triggers(
        root,
        &[
            "log",
            "-m",
            "--first-parent",
            "--no-renames",
            "--name-only",
            "--format=%x00%H",
            base,
        ],
    )?;
    for (commit, names_text) in raw
        .split('\0')
        .skip(1)
        .filter_map(|block| block.split_once('\n'))
    {
        let touches_kind = names_text
            .lines()
            .filter(|p| !p.is_empty())
            .any(|p| kind.matches_path(p));
        if touches_kind {
            let found = scan_kinds_at_ref(root, std::slice::from_ref(kind), commit);
            if found.first().is_some_and(|m| m.count > 0) {
                return Some(commit.to_owned());
            }
        }
    }
    None
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn judge_triggers(root: &Path, explicit_base: Option<&str>) -> TriggerJudgeOutcome {
    let Some(base) = crate::gates::base_commit(root, explicit_base) else {
        return TriggerJudgeOutcome {
            passed: true,
            lines: vec![String::from(
                "triggers: green: there is no commit to compare the tree with; nothing is judged",
            )],
        };
    };
    let spec = format!("{base}:{BINDING_REL}");
    let Some(before_binding) = git_raw_triggers(root, &["show", &spec]) else {
        let short: String = base.chars().take(9).collect();
        return TriggerJudgeOutcome {
            passed: true,
            lines: vec![format!(
                "triggers: green: the base {short} holds no {BINDING_REL}, so this change is the adoption and nothing is judged; the route lists what is owed"
            )],
        };
    };
    let (kinds, _) = parse_triggers_table(&before_binding);
    let head_binding = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let bound_at_head: BTreeSet<String> = parse_binding_gate_rows(&head_binding)
        .into_iter()
        .filter(|row| row.later_trigger().is_none())
        .map(|row| row.question)
        .collect();
    let at_base = scan_kinds_at_ref(root, &kinds, &base);
    let head_tracked = list_tracked_files(root);
    let at_head = scan_kinds(root, &kinds, &head_tracked);
    let before_rows = parse_binding_gate_rows(&before_binding);
    let before_events = parse_life_events(&before_binding);
    let lifecycle = read_project_lifecycle(root);
    let owing: Vec<OwedTrigger> =
        compute_owed_triggers_for_lifecycle(&before_rows, &at_head, &before_events, &lifecycle)
            .into_iter()
            .filter(|row| !bound_at_head.contains(&row.question))
            .collect();

    let mut notes = Vec::new();
    let mut problems = Vec::new();
    let unbound_outbound = unbound_outbound_call_rows(&head_binding);
    if !unbound_outbound.is_empty() {
        let outbound_ev = find_outbound_call_evidence(root, &head_binding, &head_tracked);
        if !outbound_ev.is_empty() {
            let names: Vec<&str> = unbound_outbound
                .iter()
                .map(|r| r.question.as_str())
                .collect();
            problems.push(format!(
                "triggers: 'outbound-call' detected ({}) while outbound safeguard rows remain `later:`: {}",
                format_listing(&outbound_ev),
                names.join(", ")
            ));
        }
    }
    for (idx, kind) in kinds.iter().enumerate() {
        let rows: Vec<&OwedTrigger> = owing.iter().filter(|r| r.name == kind.name).collect();
        let before_inst = &at_base[idx].instances;
        let head_inst = &at_head[idx].instances;
        if rows.is_empty() || head_inst.len() <= before_inst.len() {
            continue;
        }
        let names = rows
            .iter()
            .map(|r| r.question.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let earlier = if before_inst.is_empty() {
            held_before(root, &base, kind)
        } else {
            None
        };
        if before_inst.is_empty() && earlier.is_none() {
            notes.push(format!(
                "triggers: note: '{}' has arrived ({}) and owes {names}; the change that brings a kind is free. Run /ratchet:safeguard next to bind them before another is added (ADR 0030)",
                kind.name,
                format_listing(head_inst)
            ));
            continue;
        }
        let before_set: BTreeSet<&str> = before_inst.iter().map(String::as_str).collect();
        let added: Vec<String> = head_inst
            .iter()
            .filter(|label| !before_set.contains(label.as_str()))
            .cloned()
            .collect();
        let (held, adr) = match earlier {
            None => (
                format!("the base already held {}", before_inst.len()),
                "0028",
            ),
            Some(ref commit) => {
                let short: String = commit.chars().take(9).collect();
                (
                    format!(
                        "the base holds none but {short} did, so it is returning, not arriving,"
                    ),
                    "0048",
                )
            }
        };
        problems.push(format!(
            "triggers: '{}' gained {} instance(s) ({}) while {held} and these rows are still `later:`: {names}. Run /ratchet:safeguard to bind them before adding more (ADR {adr})",
            kind.name,
            added.len(),
            format_listing(&added)
        ));
    }

    let life_only_events: BTreeSet<String> = owing
        .iter()
        .filter(|row| {
            parse_trigger_expr(&row.trigger).is_ok_and(|expr| trigger_code_kinds(&expr).is_empty())
        })
        .map(|row| row.name.clone())
        .collect();
    for event in life_only_events {
        let target = format!("life:{event}");
        let names = owing
            .iter()
            .filter(|r| r.trigger == target)
            .map(|r| r.question.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        notes.push(format!(
            "triggers: note: life event '{event}' is declared and owes {names}; run /ratchet:safeguard to bind them (ADR 0028)"
        ));
    }

    let passed = problems.is_empty();
    let short_base: String = base.chars().take(12).collect();
    let verdict = if passed { "green" } else { "red" };
    let mut lines = notes;
    lines.extend(problems);
    lines.push(format!("triggers: {verdict} against {short_base}"));
    TriggerJudgeOutcome { passed, lines }
}

#[must_use]
pub fn scan_repo_triggers(root: &Path) -> TriggersReport {
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let (parsed_kinds, mut problems) = parse_triggers_table(&binding_text);
    let (source, kinds) = if parsed_kinds.is_empty() && problems.is_empty() {
        (String::from("built-in"), default_trigger_kinds())
    } else {
        (String::from(BINDING_REL), parsed_kinds)
    };
    let tracked = list_tracked_files(root);
    let mut matches = scan_kinds(root, &kinds, &tracked);
    apply_ui_e2e_trigger(root, &tracked, &mut matches);
    let outbound_ev = find_outbound_call_evidence(root, &binding_text, &tracked);
    apply_outbound_call_trigger(&outbound_ev, &mut matches, &mut problems);
    let gate_rows = parse_binding_gate_rows(&binding_text);
    let life_events = parse_life_events(&binding_text);
    let lifecycle = read_project_lifecycle(root);
    let mut owed =
        compute_owed_triggers_for_lifecycle(&gate_rows, &matches, &life_events, &lifecycle);
    if !outbound_ev.is_empty() {
        for row in unbound_outbound_call_rows(&binding_text) {
            if !owed.iter().any(|o| o.question == row.question) {
                owed.push(OwedTrigger {
                    question: row.question.clone(),
                    trigger: row
                        .later_trigger()
                        .unwrap_or("code:outbound-call")
                        .to_owned(),
                    name: String::from("outbound-call"),
                    count: outbound_ev.len(),
                });
            }
        }
    }
    check_declined_deployed_reevaluation(
        root,
        &tracked,
        &life_events,
        &lifecycle,
        &mut problems,
        &mut owed,
    );
    TriggersReport {
        source,
        kinds: matches,
        owed,
        problems,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedArchitectureReview {
    pub question: String,
    pub trigger: String,
    pub name: String,
    pub count: usize,
    pub reopens: String,
}

const REVIEW_QUESTION: &str = "architecture reviewed when its shape changes";

fn is_iso_date(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn section_has_content(text: &str, heading: &str) -> bool {
    extract_markdown_section(text, heading).is_some_and(|s| !s.trim().is_empty())
}

fn count_option_bullets(section: &str) -> usize {
    section
        .lines()
        .filter(|line| {
            if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                return rest.chars().next().is_some_and(|c| !c.is_whitespace());
            }
            let digits_end = line.bytes().take_while(u8::is_ascii_digit).count();
            digits_end > 0
                && line[digits_end..]
                    .strip_prefix(". ")
                    .is_some_and(|r| r.chars().next().is_some_and(|c| !c.is_whitespace()))
        })
        .count()
}

fn settled_review_keys(root: &Path, tracked: &[String]) -> BTreeSet<String> {
    let mut settled = BTreeSet::new();
    for path in tracked {
        if !path.starts_with("docs/adr/")
            || !Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        let Some(review_line) = text
            .lines()
            .find_map(|l| l.strip_prefix("- Architecture review:"))
        else {
            continue;
        };
        let outcome = text
            .lines()
            .find_map(|l| l.strip_prefix("- Outcome:"))
            .map(unwrap_cell);
        let decided_ok = text
            .lines()
            .find_map(|l| l.strip_prefix("- Decided:"))
            .is_some_and(|d| is_iso_date(d.trim()));
        let valid_outcome = matches!(outcome.as_deref(), Some("holds" | "changes"));
        let options_ok = outcome.as_deref() != Some("changes")
            || extract_markdown_section(&text, "## Considered options")
                .is_some_and(|s| count_option_bullets(&s) >= 2);
        if valid_outcome
            && decided_ok
            && section_has_content(&text, "## Decision")
            && section_has_content(&text, "## Refutation criterion")
            && options_ok
        {
            for key in review_line.split(',').map(unwrap_cell) {
                if !key.is_empty() {
                    settled.insert(key);
                }
            }
        }
    }
    settled
}

#[must_use]
pub fn scan_owed_reviews(root: &Path) -> Vec<OwedArchitectureReview> {
    let binding_text = fs::read_to_string(root.join(BINDING_REL)).unwrap_or_default();
    let gate_rows = parse_binding_gate_rows(&binding_text);
    let bound = gate_rows
        .iter()
        .any(|row| row.question == REVIEW_QUESTION && row.is_shipped());
    if !bound {
        return Vec::new();
    }
    let (kinds, _) = parse_triggers_table(&binding_text);
    let tracked = list_tracked_files(root);
    let matches = scan_kinds(root, &kinds, &tracked);
    let counts: BTreeMap<&str, usize> =
        matches.iter().map(|m| (m.name.as_str(), m.count)).collect();
    let life_events = parse_life_events(&binding_text);
    let settled = settled_review_keys(root, &tracked);
    let reopening = crate::application_types::load_catalogue().architecture;
    let mut owed = Vec::new();
    for (key, reopens) in reopening {
        if settled.contains(&key) {
            continue;
        }
        if let Some(kind_name) = key.strip_prefix("code:") {
            let count = counts.get(kind_name).copied().unwrap_or(0);
            if count > 0 {
                let name = kind_name.to_owned();
                owed.push(OwedArchitectureReview {
                    question: String::from("architecture review"),
                    trigger: key,
                    name,
                    count,
                    reopens,
                });
            }
        } else if let Some(event_name) = key.strip_prefix("life:")
            && life_events.contains(event_name)
        {
            let name = event_name.to_owned();
            owed.push(OwedArchitectureReview {
                question: String::from("architecture review"),
                trigger: key,
                name,
                count: 0,
                reopens,
            });
        }
    }
    owed
}

#[must_use]
pub fn format_owed_reviews_json(reviews: &[OwedArchitectureReview]) -> String {
    JsonValue::Array(
        reviews
            .iter()
            .map(|r| {
                JsonValue::Object(vec![
                    (String::from("question"), JsonValue::Str(r.question.clone())),
                    (String::from("trigger"), JsonValue::Str(r.trigger.clone())),
                    (String::from("name"), JsonValue::Str(r.name.clone())),
                    (String::from("count"), JsonValue::U64(r.count as u64)),
                    (String::from("reopens"), JsonValue::Str(r.reopens.clone())),
                ])
            })
            .collect(),
    )
    .to_json()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        BindingGateRow, KNOWN_CODE_KINDS, Regex, TriggerExpr, TriggerKind, compute_owed_triggers,
        default_trigger_kinds, eval_trigger_expr, format_listing, held_before, judge_triggers,
        parse_binding_gate_rows, parse_life_events, parse_trigger_expr, parse_triggers_table,
        scan_kinds, scan_kinds_at_ref, scan_repo_triggers, trigger_code_kinds, unwrap_cell,
    };
    use crate::json::parse_json;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-triggers-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn regex_engine_covers_alternation_groups_escapes_classes_and_quantifiers() {
        let cases = [
            (
                r"axum::routing::(?:get|post|put)\(",
                "axum::routing::post(h)",
                true,
            ),
            (
                r"axum::routing::(?:get|post|put)\(",
                "axum::routing::head(h)",
                false,
            ),
            (r"^\[\[flag\]\]", "[[flag]]", true),
            (r"^\[\[flag\]\]", "  [[flag]]", false),
            (r"^\x7c (domain|web) \x7c", "| domain |", true),
            (r"^\x7c (domain|web) \x7c", "| other |", false),
            (
                r"Worker\b|Atomic(?:Bool|U64)\b",
                "let x = AtomicBool::new(false);",
                true,
            ),
            (r"Worker\b", "Workers", false),
            (r"^a{2,3}$", "aa", true),
            (r"^a{2,3}$", "aaa", true),
            (r"^a{2,3}$", "aaaa", false),
            (r"^a{2}$", "aa", true),
            (r"^a{2,}$", "aaaa", true),
            (r"^a{0,2}$", "", true),
            (r"^a{0,}$", "", true),
            (r"^a{0,}$", "aa", true),
            (r"^a{1,2}$", "a", true),
            (r"a+?b*c?", "aab", true),
            (r"a*?b", "b", true),
            (r"a??b", "ab", true),
            (r"[a-z0-9_]+", "abc_1", true),
            (r"[^0-9]+", "abc", true),
            (r"[^0-9]+", "123", false),
            (r"[\d\w\s\t\n\x41\-]", "A", true),
            (r"\d+\s+\w+\t\n", "42  foo\t\n", true),
            (r"a.c", "abc", true),
            (r"a.c", "a\nc", false),
            (r"foo{bar}", "foo{bar}", true),
            (r"foo{2,1}", "foo{2,1}", true),
            (r"foo{2,x}", "foo{2,x}", true),
            (r"foo{2", "foo{2", true),
            (r"a{0,0}b", "b", true),
            (r"()", "", true),
        ];
        for (pat, text, expected) in cases {
            let re = Regex::compile(pat).ok();
            assert!(re.is_some(), "failed to compile {pat}");
            assert_eq!(
                re.is_some_and(|r| r.is_match(text)),
                expected,
                "pat={pat} text={text}"
            );
        }
        for bad in [
            "(unclosed",
            "(",
            "trailing)",
            "*bad",
            "+bad",
            "?bad",
            "\\",
            "\\x",
            "\\x4",
            "\\xZZ",
            "[unterminated",
            "[abc\\",
        ] {
            assert!(Regex::compile(bad).is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn trigger_expr_parser_and_evaluator_handle_boolean_combinations() -> Result<(), String> {
        let parsed =
            parse_trigger_expr("code:scheduled-work or (code:concurrency and code:outbound-call)")?;
        assert_eq!(
            trigger_code_kinds(&parsed),
            vec!["scheduled-work", "concurrency", "outbound-call"]
        );
        let mut code = BTreeSet::new();
        let life = BTreeSet::new();
        assert!(!eval_trigger_expr(&parsed, &code, &life));
        code.insert(String::from("concurrency"));
        assert!(!eval_trigger_expr(&parsed, &code, &life));
        code.insert(String::from("outbound-call"));
        assert!(eval_trigger_expr(&parsed, &code, &life));
        code.clear();
        code.insert(String::from("scheduled-work"));
        assert!(eval_trigger_expr(&parsed, &code, &life));

        let always = parse_trigger_expr("always")?;
        assert_eq!(always, TriggerExpr::Always);
        assert!(eval_trigger_expr(
            &always,
            &BTreeSet::new(),
            &BTreeSet::new()
        ));
        assert_eq!(trigger_code_kinds(&always).len(), 0);

        let life_expr = parse_trigger_expr("life:deployed and code:stored-format")?;
        let mut code2 = BTreeSet::new();
        let mut life2 = BTreeSet::new();
        code2.insert(String::from("stored-format"));
        assert!(!eval_trigger_expr(&life_expr, &code2, &life2));
        life2.insert(String::from("deployed"));
        assert!(eval_trigger_expr(&life_expr, &code2, &life2));

        for bad in [
            "",
            "   ",
            "(code:source",
            "code:source)",
            "code:",
            "life:",
            "bogus:thing",
            "`code:source`",
            "code:source and",
        ] {
            assert!(parse_trigger_expr(bad).is_err(), "expected err for {bad}");
        }
        Ok(())
    }

    #[test]
    fn parses_binding_triggers_table_and_scans_repository_files() {
        let dir = temp_dir("binding");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("target"));
        let _ = fs::write(dir.join("target/ignored.rs"), "fn main() {}\n");
        let _ = fs::write(
            dir.join("src/app.rs"),
            "fn main() {\n  let _ = std::env::var(\"KEY\");\n}\n",
        );
        let binding = "\
# Binding

- Life events: `deployed`, none

## Gates

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| format | rustfmt | 0 | `rustfmt.toml` | `just fmt` |
| bad config | later: code:config-read | 1 | `none` | `just cfg` |
| e2e | later: life:deployed | 2 | `none` | `just e2e` |
| rollback | later: life:deployed and code:stored-format | 2 | `none` | `just rb` |
| unparsed | later: (bad | 2 | `none` | `just bad` |
| skipped | none: not a service | 1 | `none` | `none` |
| shipped | `ratchet` plugin `triggers.py` | 1 | `none` | `just triggers` |
| short row | only two cells |

## Triggers

| Kind | Paths | Pattern |
| --- | --- | --- |
| source | `src/**/*.rs` | |
| config-read | `src/**/*.rs` | `std::env::(?:var\\|vars)` |
| stored-format | `none: stateless app` | |
| source | `src/**/*.rs` | |
| empty-paths | | |
| bad-regex | `src/**/*.rs` | `[unclosed` |

## Other
ignored
";
        let _ = fs::write(dir.join("docs/process/binding.md"), binding);

        let report = scan_repo_triggers(&dir);
        assert_eq!(report.source, "docs/process/binding.md");
        assert_eq!(report.problems.len(), 3);
        assert_eq!(report.kinds.len(), 3);
        assert!(report.fired_code_kinds().contains("source"));
        assert!(report.fired_code_kinds().contains("config-read"));
        assert!(!report.fired_code_kinds().contains("stored-format"));
        assert_eq!(report.owed.len(), 2);
        assert_eq!(report.owed[0].question, "bad config");
        assert_eq!(report.owed[0].count, 1);
        assert_eq!(report.owed[1].question, "e2e");
        assert_eq!(report.owed[1].count, 0);

        let text = report.format_text();
        assert!(text.contains("source: 1 (src/app.rs)"));
        assert!(text.contains("config-read: 1 (src/app.rs:2)"));
        assert!(text.contains("stored-format: none: stateless app"));
        assert!(text.contains("owed: bad config"));

        let json_str = report.to_json();
        let parsed = parse_json(&json_str);
        assert!(parsed.is_ok());

        let rows = parse_binding_gate_rows(binding);
        assert_eq!(rows[0].gate(), "fmt");
        assert!(rows[0].is_bound());
        assert!(!rows[5].is_bound());
        assert!(!rows[6].is_bound());
        let plain_row = BindingGateRow {
            question: String::from("q"),
            tool: String::from("t"),
            tier: String::from("0"),
            threshold_source: String::new(),
            command: String::from("cargo test"),
        };
        assert_eq!(plain_row.gate(), "test");
        let empty_row = BindingGateRow {
            question: String::from("q"),
            tool: String::new(),
            tier: String::from("0"),
            threshold_source: String::new(),
            command: String::new(),
        };
        assert_eq!(empty_row.gate(), "");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_shipped_recognizes_pure_cli_commands() {
        for shipped_tool in [
            "`ratchet gate flags`",
            "`ratchet conformance --incidents`",
            "`ratchet triggers`",
            "`ratchet bite --self` and `ratchet bite`",
            "`ratchet plugin-pin`",
            "`ratchet documents prunable`",
            "`ratchet quality coverage-groups`",
            "`ratchet ci jobs`",
        ] {
            let row = BindingGateRow {
                question: String::from("q"),
                tool: String::from(shipped_tool),
                tier: String::from("0"),
                threshold_source: String::new(),
                command: String::from("just q"),
            };
            assert!(row.is_shipped(), "{shipped_tool}");
            assert!(!row.is_bound(), "{shipped_tool}");
        }
        for bound_tool in [
            "`ratchet gate pins` plus `uv lock --check`",
            "`ratchet gate comments`, over `tools/comments_list.py`",
            "`pytest`",
        ] {
            let row = BindingGateRow {
                question: String::from("q"),
                tool: String::from(bound_tool),
                tier: String::from("0"),
                threshold_source: String::new(),
                command: String::from("just q"),
            };
            assert!(!row.is_shipped(), "{bound_tool}");
            assert!(row.is_bound(), "{bound_tool}");
        }
    }

    #[test]
    fn fallback_builtin_triggers_and_helpers_work_without_binding() {
        let dir = temp_dir("builtin");
        let _ = fs::create_dir_all(dir.join("src/auth"));
        let _ = fs::write(dir.join("src/auth/login.rs"), "fn main() {}\n");
        let _ = fs::write(dir.join("Dockerfile"), "FROM scratch\n");
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(dir.join("missing-target"), dir.join("dangling"));
        let report = scan_repo_triggers(&dir);
        assert_eq!(report.source, "built-in");
        assert_eq!(report.kinds.len(), KNOWN_CODE_KINDS.len());
        assert!(report.fired_code_kinds().contains("source"));
        assert!(report.fired_code_kinds().contains("container"));
        assert!(report.fired_code_kinds().contains("auth"));
        assert!(report.format_text().contains("scheduled-work: 0"));

        let many: Vec<String> = (1..=7).map(|i| format!("f{i}.rs")).collect();
        assert_eq!(
            format_listing(&many),
            "f1.rs, f2.rs, f3.rs, f4.rs, f5.rs and 2 more"
        );
        assert_eq!(unwrap_cell(" `` foo `` "), "foo");
        assert_eq!(default_trigger_kinds().len(), KNOWN_CODE_KINDS.len());

        let bad_kind = vec![TriggerKind {
            name: String::from("bad"),
            paths: vec![String::from("src/**")],
            pattern: Some(String::from("[unclosed")),
            never: String::new(),
        }];
        let scanned = scan_kinds(&dir, &bad_kind, &[String::from("src/auth/login.rs")]);
        assert_eq!(scanned[0].count, 0);

        let rows = vec![
            BindingGateRow {
                question: String::from("q1"),
                tool: String::from("later: life:deployed and life:depended-on"),
                tier: String::from("2"),
                threshold_source: String::new(),
                command: String::from("just q1"),
            },
            BindingGateRow {
                question: String::from("q2"),
                tool: String::from("later: always"),
                tier: String::from("0"),
                threshold_source: String::new(),
                command: String::from("just q2"),
            },
            BindingGateRow {
                question: String::from("q3"),
                tool: String::from("later: life:deployed and code:source"),
                tier: String::from("1"),
                threshold_source: String::new(),
                command: String::from("just q3"),
            },
            BindingGateRow {
                question: String::from("q4"),
                tool: String::from("later: code:scheduled-work or (code:source and code:source)"),
                tier: String::from("1"),
                threshold_source: String::new(),
                command: String::from("just q4"),
            },
        ];
        let life = parse_life_events("- Life events: deployed, depended-on\n");
        let owed = compute_owed_triggers(&rows, &report.kinds, &life);
        assert_eq!(owed.len(), 3);
        assert_eq!(owed[0].name, "deployed");
        assert_eq!(owed[1].name, "source");
        assert_eq!(owed[2].name, "source");
        assert_eq!(
            trigger_code_kinds(
                &parse_trigger_expr("code:source and code:source").unwrap_or(TriggerExpr::Always)
            ),
            vec!["source"]
        );

        let (empty_k, empty_p) = parse_triggers_table("# No triggers here\n");
        assert!(empty_k.is_empty() && empty_p.is_empty());

        // Exercise git ls-files path and non-existent dir walk_files path
        let _ = std::process::Command::new("git")
            .args(["-C", &dir.to_string_lossy(), "init", "-q"])
            .status();
        let _ = std::process::Command::new("git")
            .args(["-C", &dir.to_string_lossy(), "add", "Dockerfile"])
            .status();
        let git_files = super::list_tracked_files(&dir);
        assert!(git_files.contains(&String::from("Dockerfile")));
        let missing_files = super::list_tracked_files(&dir.join("does-not-exist"));
        assert_eq!(missing_files.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_owed_architecture_reviews_and_respects_settled_adrs() {
        let dir = temp_dir("reviews");
        assert_eq!(super::scan_owed_reviews(&dir).len(), 0);

        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("docs/adr"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/server.rs"), "TcpListener::bind();\n");
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n",
                "- Life events: `deployed`, `irreplaceable-data`\n\n",
                "## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| architecture reviewed when its shape changes | `ratchet` plugin `ratchet triggers` | 1 | Triggers | `just triggers` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| listener | `src/**/*.rs` | `TcpListener::bind` |\n",
            ),
        );
        // Unrelated ADR (no review line) and valid ADR settling life:deployed and code:listener?
        // First settle only life:deployed (with Outcome: changes + 2 options) and leave listener + irreplaceable-data owed.
        let _ = fs::write(dir.join("docs/adr/0001-plain.md"), "# Plain ADR\n");
        let _ = fs::write(
            dir.join("docs/adr/0002-deployed.md"),
            concat!(
                "# ADR 0002\n",
                "- Architecture review: `life:deployed`, , \n",
                "- Outcome: changes\n",
                "- Decided: 2026-01-01\n\n",
                "## Considered options\n",
                "1. First option\n",
                "- Second option\n\n",
                "## Decision\nWe chose option 1.\n\n",
                "## Refutation criterion\nBreaks under load.\n",
            ),
        );
        // Also an invalid ADR (missing options for changes) that must NOT settle life:irreplaceable-data
        let _ = fs::write(
            dir.join("docs/adr/0003-incomplete.md"),
            concat!(
                "# ADR 0003\n",
                "- Architecture review: `life:irreplaceable-data`\n",
                "- Outcome: changes\n",
                "- Decided: 2026-01-01\n\n",
                "## Considered options\n- Only one\n\n",
                "## Decision\nX\n\n",
                "## Refutation criterion\nY\n",
            ),
        );
        let owed = super::scan_owed_reviews(&dir);
        assert!(
            owed.iter()
                .any(|r| r.trigger == "code:listener" && r.count == 1)
        );
        assert!(
            owed.iter()
                .any(|r| r.trigger == "life:irreplaceable-data" && r.count == 0)
        );
        assert!(!owed.iter().any(|r| r.trigger == "life:deployed"));
        let json = super::format_owed_reviews_json(&owed);
        assert!(parse_json(&json).is_ok());
        assert!(json.contains("\"reopens\""));

        // Non-existent file in tracked list skips cleanly
        let settled_missing =
            super::settled_review_keys(&dir, &[String::from("docs/adr/missing.md")]);
        assert!(settled_missing.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reevaluates_declined_life_deployed_when_deployment_files_change_after_decline() {
        let dir = temp_dir("deployed-reeval");
        let _ = fs::create_dir_all(dir.join(".ratchet"));
        let _ = fs::write(dir.join("Dockerfile"), "FROM scratch\n");
        let _ = fs::write(dir.join("Containerfile"), "FROM scratch\n");
        let _ = fs::write(
            dir.join(".ratchet/events.tsv"),
            concat!(
                "date\tevent\tsign\tstatus\n",
                "2020-01-01\tlife:deployed\tDockerfile\tdeclined\n",
            ),
        );
        let draft_containers = scan_repo_triggers(&dir);
        assert_eq!(draft_containers.problems.len(), 0);
        assert_eq!(draft_containers.owed.len(), 0);

        let _ = fs::write(dir.join("fly.toml"), "app = \"demo\"\n");
        let _ = fs::write(
            dir.join(".ratchet/events.tsv"),
            "date\tevent\tsign\tstatus\n2099-01-01\tlife:deployed\tfly.toml\tdeclined\n",
        );
        let future_decline = scan_repo_triggers(&dir);
        assert_eq!(future_decline.problems.len(), 0);

        let _ = fs::write(
            dir.join(".ratchet/events.tsv"),
            concat!(
                "date\tevent\tsign\tstatus\n",
                "2020-01-01\tlife:deployed\tfly.toml\tdeclined\n",
                "2019-06-01\tlife:deployed\tfly.toml\tdeclined\n",
                "2021-01-01\tlife:deployed\tfly.toml\tdeclined\n",
            ),
        );
        let stale_decline = scan_repo_triggers(&dir);
        assert!(
            stale_decline
                .problems
                .iter()
                .any(|p| p.contains("life:deployed") && p.contains("fly.toml")),
            "problems={:?}",
            stale_decline.problems
        );
        assert!(
            stale_decline
                .owed
                .iter()
                .any(|o| o.trigger == "life:deployed" && o.count >= 1),
            "owed={:?}",
            stale_decline.owed
        );

        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n- Life events: `deployed`\n",
        );
        let already_deployed = scan_repo_triggers(&dir);
        assert_eq!(already_deployed.problems.len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outbound_call_ignores_dev_deps_and_pre_launch_rollback_stays_gated() {
        let dir = temp_dir("outbound-clean");
        let run_git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "git {args:?}");
        };
        run_git(&["init", "-q", "-b", "main"]);
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("migrations"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("custom_tests"));
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\nlifecycle = \"draft\"\n",
        );
        let _ = fs::write(dir.join("migrations/001.sql"), "CREATE TABLE t (id INT);\n");
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n- Application types: `service`\n- Life events: none\n- Stakes: high-consequence\n\n",
                "## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| rolls back safely | later: code:stored-format | 1 | `none` | `just rollback` |\n",
                "| survives failing dependencies | later: code:outbound-call | 1 | `none` | `just dependency-faults` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| stored-format | `migrations/**/*.sql` | |\n\n",
                "## Test paths\n\n",
                "- Tests: `custom_tests/**`\n",
            ),
        );
        let _ = fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dev-dependencies]\nreqwest = \"0.12\"\n",
        );
        let _ = fs::write(
            dir.join("custom_tests/helper.rs"),
            "pub fn t() { let _ = reqwest::get(\"http://localhost\"); }\n",
        );
        let _ = fs::write(
            dir.join("src/lib.rs"),
            "pub fn prefetch(x: i32) -> i32 { let _ = \"reqwest in string\"; x }\n\n#[cfg(test)]\nmod tests {\n    fn t() { let _ = reqwest::Client::new(); }\n}\n",
        );
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "chore: baseline"]);
        run_git(&["checkout", "-q", "-b", "feat/net"]);

        let clean_rep = scan_repo_triggers(&dir);
        assert!(!clean_rep.fired_code_kinds().contains("outbound-call"));
        assert_eq!(clean_rep.owed.len(), 0);
        assert!(judge_triggers(&dir, Some("main")).passed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outbound_call_detection_fails_closed_across_manifests_and_sources() {
        let dir = temp_dir("outbound-stacks");
        let put = |rel: &str, s: &str| {
            let _ = fs::write(dir.join(rel), s);
        };
        let run_git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "git {args:?}");
        };
        run_git(&["init", "-q", "-b", "main"]);
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("src"));
        put(
            "docs/process/binding.md",
            concat!(
                "# Binding\n\n- Application types: `service`\n- Life events: none\n\n",
                "## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| survives failing dependencies | later: code:outbound-call | 1 | `none` | `just dependency-faults` |\n",
                "| test doubles match real adapters | later: code:outbound-call | 1 | `none` | `just double-parity` |\n",
                "| outbound SSRF refusal | later: code:outbound-call and code:untrusted-input | 1 | `none` | `just ssrf-refusal` |\n",
                "| fail-closed on stale or out-of-bounds input | later: code:outbound-call | 1 | `none` | `just fail-closed` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| outbound-call | `none: claimed offline` | |\n",
            ),
        );
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "chore: baseline"]);
        run_git(&["checkout", "-q", "-b", "feat/net"]);

        put(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies.hyper]\nversion = \"1\"\n",
        );
        put("package.json", "{\"dependencies\":{\"axios\":\"^1.7\"}}\n");
        put(
            "pyproject.toml",
            "[project]\nname = \"demo\"\ndependencies = [\"httpx>=0.27\"]\n\n[tool.poetry.dependencies]\naiohttp = \"^3.9\"\n",
        );
        put(
            "src/web.ts",
            "import axios from \"axios\";\nexport async function call(u: string) { return fetch(u); }\n",
        );
        put(
            "src/client.go",
            "package main\nimport \"net/http\"\nfunc f() { _, _ = http.Get(\"https://example.com\") }\n",
        );
        put("src/pyclient.py", "# comment\nimport urllib.request\n");
        put(
            "src/net.rs",
            "pub fn call() {\n    let _s = \"escaped \\\"reqwest\\\"\"; // trailing\n    let _b = /* reqwest */ my_reqwest_helper();\n    let _ = reqwest::get(\"https://example.com\");\n}\n#[cfg(test)]\nfn helper_only() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let _ = ureq::get(\"https://example.com\"); }\n}\n",
        );
        run_git(&["add", "-A"]);

        let fired_rep = scan_repo_triggers(&dir);
        assert!(fired_rep.fired_code_kinds().contains("outbound-call"));
        assert!(
            fired_rep
                .problems
                .iter()
                .any(|p| p.contains("outbound-call") && p.contains("claimed offline"))
        );
        for q in [
            "survives failing dependencies",
            "test doubles match real adapters",
            "outbound SSRF refusal",
            "fail-closed on stale or out-of-bounds input",
        ] {
            assert!(fired_rep.owed.iter().any(|o| o.question == q));
        }
        let judged = judge_triggers(&dir, Some("main"));
        assert!(!judged.passed, "{}", judged.format_text());
        assert!(
            judged
                .format_text()
                .contains("outbound safeguard rows remain `later:`")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outbound_call_handles_unmentioned_binding_and_malformed_configs() {
        let dir = temp_dir("outbound-malformed");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n[dependencies]\nreqwest = \"0.12\"\n",
        );
        let _ = fs::write(dir.join("ratchet.toml"), "broken = [\n");
        let _ = fs::write(dir.join("package.json"), "not-json\n");
        let _ = fs::write(dir.join("pyproject.toml"), "[project]\nname = \"clean\"\n");
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Triggers\n\n| Kind | Paths | Pattern |\n| --- | --- | --- |\n| source | `src/**` | |\n",
        );
        let unmentioned_rep = scan_repo_triggers(&dir);
        assert!(unmentioned_rep.fired_code_kinds().contains("outbound-call"));
        let _ = fs::write(dir.join("pyproject.toml"), "broken = [\n");
        assert!(!super::is_deployment_file("docker-compose.yml", true));
        assert!(super::is_deployment_file("docker-compose.yml", false));
        assert!(!super::is_deployment_file("Dockerfile.prod", false));
        assert!(!super::is_deployment_file("Containerfile.dev", false));
        let _ = scan_repo_triggers(&dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reevaluates_declined_life_deployed_using_git_log_and_mtime_fallback() {
        let git_dir = temp_dir("deployed-reeval-git");
        let run_git = |args: &[&str], date: Option<&str>| {
            let mut cmd = std::process::Command::new("git");
            cmd.arg("-C")
                .arg(&git_dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid");
            if let Some(d) = date {
                cmd.env("GIT_AUTHOR_DATE", d).env("GIT_COMMITTER_DATE", d);
            }
            let _ = cmd.output();
        };
        run_git(&["init", "-q", "-b", "main"], None);
        let _ = fs::create_dir_all(git_dir.join("deploy"));
        let _ = fs::create_dir_all(git_dir.join(".ratchet"));
        let _ = fs::write(git_dir.join("deploy/app.yaml"), "kind: Deployment\n");
        run_git(&["add", "deploy/app.yaml"], None);
        run_git(
            &["commit", "-q", "--no-gpg-sign", "-m", "old deploy"],
            Some("2024-05-01T12:00:00Z"),
        );
        let _ = fs::write(
            git_dir.join(".ratchet/events.tsv"),
            "date\tevent\tsign\tstatus\n2025-01-01\tdeployed\tdeploy/app.yaml\tdeclined\n",
        );
        let before_new = scan_repo_triggers(&git_dir);
        assert_eq!(before_new.problems.len(), 0);

        let _ = fs::write(git_dir.join("fly.toml"), "app = \"demo\"\n");
        run_git(&["add", "fly.toml"], None);
        let staged_uncommitted = scan_repo_triggers(&git_dir);
        assert!(
            staged_uncommitted
                .problems
                .iter()
                .any(|p| p.contains("life:deployed") && p.contains("fly.toml")),
            "problems={:?}",
            staged_uncommitted.problems
        );
        run_git(
            &["commit", "-q", "--no-gpg-sign", "-m", "new fly"],
            Some("2026-06-01T12:00:00Z"),
        );
        let after_new = scan_repo_triggers(&git_dir);
        assert!(
            after_new
                .problems
                .iter()
                .any(|p| p.contains("life:deployed") && p.contains("fly.toml")),
            "problems={:?}",
            after_new.problems
        );
        let _ = fs::remove_dir_all(&git_dir);
    }

    #[test]
    fn fires_user_interface_when_html_ui_file_and_browser_e2e_suite_coexist() {
        let dir = temp_dir("ui-e2e");
        let _ = fs::create_dir_all(dir.join("web"));
        let _ = fs::write(dir.join("web/index.html"), "<html><body>hi</body></html>\n");

        let _ = fs::write(
            dir.join("package.json"),
            r#"{"dependencies":{"react":"18"}}"#,
        );
        let only_html = scan_repo_triggers(&dir);
        assert!(!only_html.fired_code_kinds().contains("user-interface"));

        let _ = fs::create_dir_all(dir.join("tests/e2e"));
        let _ = fs::write(
            dir.join("tests/e2e/home.spec.ts"),
            "test('home', () => {});\n",
        );
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| ui faults | later: code:user-interface | 1 | `none` | `just ui-faults` |\n",
            ),
        );
        let with_e2e = scan_repo_triggers(&dir);
        assert!(with_e2e.fired_code_kinds().contains("user-interface"));
        let ui_match = with_e2e.kinds.iter().find(|k| k.name == "user-interface");
        assert!(
            ui_match.is_some_and(|m| m.count >= 2),
            "expected count >= 2, got {ui_match:?}"
        );
        assert!(
            with_e2e
                .owed
                .iter()
                .any(|o| o.question == "ui faults" && o.name == "user-interface")
        );

        let _ = fs::remove_dir_all(dir.join("tests"));
        let _ = fs::write(
            dir.join("package.json"),
            r#"{"devDependencies":{"@playwright/test":"1.0.0"}}"#,
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| ui faults | later: code:user-interface | 1 | `none` | `just ui-faults` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| source | `src/**/*.rs` | |\n",
            ),
        );
        let with_pkg = scan_repo_triggers(&dir);
        assert!(with_pkg.fired_code_kinds().contains("user-interface"));
        assert!(
            with_pkg
                .owed
                .iter()
                .any(|o| o.question == "ui faults" && o.name == "user-interface")
        );

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| user-interface | `none: backend only` | |\n",
            ),
        );
        let never_ui = scan_repo_triggers(&dir);
        assert!(!never_ui.fired_code_kinds().contains("user-interface"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn judge_triggers_and_format_count_text_cover_base_owed_settled_and_declined() {
        let dir = temp_dir("judge-trig");
        let run_git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "git {args:?} failed");
        };
        run_git(&["init", "-q", "-b", "main"]);
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n- Application types: `service`\n- Life events: `deployed`\n\n",
                "## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| wire compat | later: code:entry-point | 1 | `none` | `just wire` |\n",
                "| deployed gate | later: life:deployed | 1 | `none` | `just dep` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| entry-point | `routes/**` | |\n",
                "| listener | `srv/**` | |\n",
            ),
        );
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn f() {}\nlet x = 1;\n");
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "init"]);
        run_git(&["checkout", "-q", "-b", "feat/t"]);

        // Clean base: count text & judge green (except life:deployed which is not code-kind -> held in base)
        let rep0 = scan_repo_triggers(&dir);
        let count_txt = rep0.format_count_text();
        assert!(count_txt.contains("entry-point: 0"));

        let _ = fs::create_dir_all(dir.join("routes"));
        let _ = fs::write(
            dir.join("routes/api.py"),
            "def handler():\n    return 200\n",
        );
        run_git(&["add", "routes/api.py"]);
        let rep1 = scan_repo_triggers(&dir);
        assert!(rep1.format_count_text().contains("entry-point: 1"));

        let judged_arrive = judge_triggers(&dir, Some("main"));
        assert!(judged_arrive.passed, "{}", judged_arrive.format_text());
        assert!(judged_arrive.format_text().contains("has arrived"));
        assert!(
            judged_arrive
                .format_text()
                .contains("life event 'deployed'")
        );

        run_git(&["commit", "-q", "-m", "feat: add route"]);
        let _ = fs::write(
            dir.join("routes/second.py"),
            "def second():\n    return 200\n",
        );
        run_git(&["add", "routes/second.py"]);
        let judged_held = judge_triggers(&dir, Some("HEAD"));
        assert!(!judged_held.passed);
        assert!(judged_held.format_text().contains("base already held 1"));

        let _ = fs::remove_dir_all(dir.join("routes"));
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "chore: drop routes"]);
        let _ = fs::create_dir_all(dir.join("routes"));
        let _ = fs::write(dir.join("routes/back.py"), "def back():\n    return 200\n");
        run_git(&["add", "routes/back.py"]);
        let judged_return = judge_triggers(&dir, Some("HEAD"));
        assert!(!judged_return.passed);
        assert!(judged_return.format_text().contains("returning"));

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n- Application types: `service`\n- Life events: `deployed`\n\n",
                "## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| wire compat | `just wire` | 1 | `none` | `just wire` |\n",
                "| deployed gate | `just dep` | 1 | `none` | `just dep` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| entry-point | `routes/**` | |\n",
                "| listener | `srv/**` | |\n",
            ),
        );
        let judged_ok = judge_triggers(&dir, Some("HEAD"));
        assert!(judged_ok.passed, "{}", judged_ok.format_text());
        assert!(judged_ok.format_text().contains("triggers: green"));

        let adopt_dir = temp_dir("judge-adopt");
        let run_adopt_git = |args: &[&str]| {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&adopt_dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output();
        };
        run_adopt_git(&["init", "-q", "-b", "main"]);
        let _ = fs::write(adopt_dir.join("a.txt"), "hi\n");
        run_adopt_git(&["add", "."]);
        run_adopt_git(&["commit", "-q", "-m", "init"]);
        run_adopt_git(&["checkout", "-q", "-b", "feat/adopt"]);
        let adopt_out = judge_triggers(&adopt_dir, Some("main"));
        assert!(adopt_out.passed);
        assert!(adopt_out.format_text().contains("adoption"));
        let _ = fs::remove_dir_all(&adopt_dir);

        // Non-git dir fallback (base = None)
        let nogit = temp_dir("judge-nogit");
        let _ = fs::create_dir_all(nogit.join("docs/process"));
        let _ = fs::write(
            nogit.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| g | `true` | 0 | `none` | `true` |\n",
        );
        let ng_out = judge_triggers(&nogit, None);
        assert!(ng_out.passed);
        assert!(
            held_before(
                &nogit,
                "HEAD",
                &TriggerKind {
                    name: String::from("entry-point"),
                    paths: vec![String::from("routes/**")],
                    pattern: None,
                    never: String::new(),
                }
            )
            .is_none()
        );

        // Exercise scan_kinds_at_ref with never kind, valid pattern, invalid regex pattern, and held_before with empty commit
        run_git(&["commit", "--allow-empty", "-q", "-m", "chore: empty"]);
        let _ = held_before(
            &dir,
            "HEAD",
            &TriggerKind {
                name: String::from("listener"),
                paths: vec![String::from("srv/**")],
                pattern: None,
                never: String::new(),
            },
        );
        let kinds_mixed = vec![
            TriggerKind {
                name: String::from("never-kind"),
                paths: Vec::new(),
                pattern: None,
                never: String::from("not applicable"),
            },
            TriggerKind {
                name: String::from("pat-hit"),
                paths: vec![String::from("src/**")],
                pattern: Some(String::from("pub fn")),
                never: String::new(),
            },
            TriggerKind {
                name: String::from("pat-bad"),
                paths: vec![String::from("src/**")],
                pattern: Some(String::from("[unclosed")),
                never: String::new(),
            },
        ];
        let scanned_ref = scan_kinds_at_ref(&dir, &kinds_mixed, "HEAD");
        assert_eq!(scanned_ref.len(), 3);
        assert_eq!(scanned_ref[0].count, 0);
        assert_eq!(scanned_ref[1].count, 1);
        assert_eq!(scanned_ref[2].count, 0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&nogit);
    }

    #[test]
    fn outbound_call_handles_external_cfg_test_mod_rust_lifetimes_and_attributes() {
        let dir = temp_dir("outbound-rs-edge");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(
            dir.join("src/lib.rs"),
            concat!(
                "#[cfg(test)]\n",
                "mod tests; // external test module\n",
                "#[cfg(test)] mod more_tests;\n",
                "#[cfg(test)]\n",
                "mod inline_tests {\n",
                "    fn t() { let _ = ureq::get(\"https://ignored\"); }\n",
                "}\n",
                "pub fn with_lifetime<'a>(url: &'a str) { let _ = 'x'; let _ = '\\x7f'; let _ = reqwest::get(url); }\n",
                "#[inline] pub fn attr_on_same_line(u: &str) { let _ = reqwest::get(u); }\n",
            ),
        );
        let _ = fs::write(
            dir.join("src/py_div.py"),
            "q = 10 // 2; import httpx # comment\n",
        );
        let tracked = vec![String::from("src/lib.rs"), String::from("src/py_div.py")];
        let hits = super::find_outbound_call_evidence(&dir, "", &tracked);
        assert!(
            hits.contains(&String::from("src/lib.rs:8")),
            "hits={hits:?}"
        );
        assert!(
            hits.contains(&String::from("src/lib.rs:9")),
            "hits={hits:?}"
        );
        assert!(
            hits.contains(&String::from("src/py_div.py:1")),
            "hits={hits:?}"
        );
        assert!(
            !hits.contains(&String::from("src/lib.rs:6")),
            "hits={hits:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outbound_call_handles_none_globs_non_outbound_deps_missing_files_and_merge() {
        let binding = concat!(
            "# Binding\n\n",
            "## Test paths\n\n",
            "- Tests: `tests/**`, `none: no extra tests`, `   `\n",
        );
        let globs = super::extract_binding_test_globs(binding);
        assert_eq!(globs, vec![String::from("tests/**")]);

        let dir = temp_dir("outbound-cov-edges");
        let _ = fs::write(
            dir.join("pyproject.toml"),
            concat!(
                "[project]\n",
                "dependencies = [\"click>=8.0\", \"httpx>=0.27\"]\n",
                "[tool.poetry.dependencies]\n",
                "python = \"^3.12\"\n",
                "aiohttp = \"^3.9\"\n",
            ),
        );
        let tracked = vec![
            String::from("pyproject.toml"),
            String::from("sub/Cargo.toml"),
            String::from("sub/package.json"),
            String::from("sub/pyproject.toml"),
            String::from("src/missing.rs"),
        ];
        let hits = super::find_outbound_call_evidence(&dir, binding, &tracked);
        assert_eq!(
            hits,
            vec![
                String::from("pyproject.toml:2"),
                String::from("pyproject.toml:5"),
            ]
        );
        let _ = fs::remove_dir_all(&dir);

        let mut matches = vec![super::TriggerMatch {
            name: String::from("outbound-call"),
            count: 1,
            never: String::new(),
            instances: vec![String::from("src/existing.rs")],
        }];
        let mut problems = Vec::new();
        super::apply_outbound_call_trigger(
            &[String::from("src/new.rs:4")],
            &mut matches,
            &mut problems,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(matches[0].count, 2);
        assert!(
            matches[0]
                .instances
                .contains(&String::from("src/existing.rs"))
        );
        assert!(matches[0].instances.contains(&String::from("src/new.rs:4")));
    }
}
