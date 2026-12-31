use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use crate::json::JsonValue;
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::{list_workspace_files, normalize_rel_path};

use super::lexer::{
    SourceLang, TokKind, Token, inner_span, is_product_exempt_test_path, lex_source,
    load_configured_test_globs, skip_balanced, strip_rust_cfg_test_tokens,
};
use super::{
    THRESHOLDS_REL, git_changed_files, git_raw_output, git_show_file, json_f64, json_strings,
    resolve_base_commit, round_four_decimals, round_one_decimal, walk_files_recursive,
};

#[derive(Debug, Clone, PartialEq)]
pub struct MetricsCeilings {
    pub max_cognitive: Option<usize>,
    pub max_cyclomatic: Option<usize>,
    pub max_halstead_volume: Option<f64>,
    pub max_halstead_difficulty: Option<f64>,
    pub max_halstead_bugs: Option<f64>,
    pub max_halstead_effort: Option<f64>,
    pub max_nesting: Option<usize>,
    pub max_params: Option<usize>,
    pub max_lcom4: Option<usize>,
    pub max_fanout: Option<usize>,
}

impl Default for MetricsCeilings {
    fn default() -> Self {
        Self {
            max_cognitive: Some(25),
            max_cyclomatic: Some(25),
            max_halstead_volume: Some(1500.0),
            max_halstead_difficulty: Some(35.0),
            max_halstead_bugs: Some(0.5),
            max_halstead_effort: None,
            max_nesting: Some(5),
            max_params: Some(7),
            max_lcom4: Some(3),
            max_fanout: Some(32),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MetricsOptions {
    pub paths: Vec<PathBuf>,
    pub include_tests: bool,
    pub report_only: bool,
    pub cli_ceilings: MetricsCeilingsOverride,
}

#[derive(Debug, Clone, Default)]
pub struct MetricsCeilingsOverride {
    pub max_cognitive: Option<usize>,
    pub max_cyclomatic: Option<usize>,
    pub max_halstead_volume: Option<f64>,
    pub max_halstead_difficulty: Option<f64>,
    pub max_halstead_bugs: Option<f64>,
    pub max_halstead_effort: Option<f64>,
    pub max_nesting: Option<usize>,
    pub max_params: Option<usize>,
    pub max_lcom4: Option<usize>,
    pub max_fanout: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HalsteadMetrics {
    pub distinct_operators: usize,
    pub distinct_operands: usize,
    pub total_operators: usize,
    pub total_operands: usize,
    pub vocabulary: usize,
    pub length: usize,
    pub volume: f64,
    pub difficulty: f64,
    pub effort: f64,
    pub bugs: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionMetrics {
    pub name: String,
    pub line: u32,
    pub params: usize,
    pub cognitive: usize,
    pub cyclomatic: usize,
    pub max_nesting: usize,
    pub halstead: HalsteadMetrics,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileMetrics {
    pub path: String,
    pub language: &'static str,
    pub functions: Vec<FunctionMetrics>,
    pub lcom4: usize,
    pub efferent_fanout: usize,
    pub peak_cognitive: usize,
    pub total_cognitive: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricViolation {
    pub path: String,
    pub line: u32,
    pub symbol: String,
    pub metric: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricSummaryStats {
    pub peak_cognitive: usize,
    pub peak_cyclomatic: usize,
    pub peak_halstead_volume: f64,
    pub peak_halstead_difficulty: f64,
    pub peak_halstead_bugs: f64,
    pub p95_halstead_bugs: f64,
    pub peak_nesting: usize,
    pub peak_params: usize,
    pub peak_lcom4: usize,
    pub p95_lcom4: usize,
    pub peak_fanout: usize,
}

#[derive(Debug, Clone)]
pub struct MetricsReport {
    pub ok: bool,
    pub scanned_files: usize,
    pub exempted_files: usize,
    pub scanned_functions: usize,
    pub ceilings: MetricsCeilings,
    pub stats: MetricSummaryStats,
    pub files: Vec<FileMetrics>,
    pub violations: Vec<MetricViolation>,
}

impl MetricsReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "metrics: scanned {} product file(s), {} function(s) ({} test/non-product file(s) exempted)",
            self.scanned_files, self.scanned_functions, self.exempted_files
        );
        let _ = writeln!(
            out,
            "metrics: peaks: cognitive={}, cyclomatic={}, halstead_volume={:.1}, halstead_difficulty={:.1}, halstead_bugs={:.3} (p95={:.3}), nesting={}, params={}, lcom4={} (p95={}), fanout={}",
            self.stats.peak_cognitive,
            self.stats.peak_cyclomatic,
            self.stats.peak_halstead_volume,
            self.stats.peak_halstead_difficulty,
            self.stats.peak_halstead_bugs,
            self.stats.p95_halstead_bugs,
            self.stats.peak_nesting,
            self.stats.peak_params,
            self.stats.peak_lcom4,
            self.stats.p95_lcom4,
            self.stats.peak_fanout,
        );
        if self.violations.is_empty() {
            let _ = writeln!(out, "metrics: green");
        } else {
            for v in &self.violations {
                let _ = writeln!(
                    out,
                    "metrics: red: {}:{}: {} [{}]: {}",
                    v.path, v.line, v.symbol, v.metric, v.detail
                );
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let viols: Vec<JsonValue> = self
            .violations
            .iter()
            .map(|v| {
                JsonValue::Object(vec![
                    (String::from("path"), JsonValue::Str(v.path.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(v.line))),
                    (String::from("symbol"), JsonValue::Str(v.symbol.clone())),
                    (
                        String::from("metric"),
                        JsonValue::Str(String::from(v.metric)),
                    ),
                    (String::from("detail"), JsonValue::Str(v.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("scanned_files"),
                JsonValue::U64(self.scanned_files as u64),
            ),
            (
                String::from("exempted_files"),
                JsonValue::U64(self.exempted_files as u64),
            ),
            (
                String::from("scanned_functions"),
                JsonValue::U64(self.scanned_functions as u64),
            ),
            (
                String::from("stats"),
                JsonValue::Object(vec![
                    (
                        String::from("peak_cognitive"),
                        JsonValue::U64(self.stats.peak_cognitive as u64),
                    ),
                    (
                        String::from("peak_cyclomatic"),
                        JsonValue::U64(self.stats.peak_cyclomatic as u64),
                    ),
                    (
                        String::from("peak_halstead_volume"),
                        json_f64(self.stats.peak_halstead_volume),
                    ),
                    (
                        String::from("peak_halstead_difficulty"),
                        json_f64(self.stats.peak_halstead_difficulty),
                    ),
                    (
                        String::from("peak_halstead_bugs"),
                        json_f64(self.stats.peak_halstead_bugs),
                    ),
                    (
                        String::from("p95_halstead_bugs"),
                        json_f64(self.stats.p95_halstead_bugs),
                    ),
                    (
                        String::from("peak_nesting"),
                        JsonValue::U64(self.stats.peak_nesting as u64),
                    ),
                    (
                        String::from("peak_params"),
                        JsonValue::U64(self.stats.peak_params as u64),
                    ),
                    (
                        String::from("peak_lcom4"),
                        JsonValue::U64(self.stats.peak_lcom4 as u64),
                    ),
                    (
                        String::from("p95_lcom4"),
                        JsonValue::U64(self.stats.p95_lcom4 as u64),
                    ),
                    (
                        String::from("peak_fanout"),
                        JsonValue::U64(self.stats.peak_fanout as u64),
                    ),
                ]),
            ),
            (String::from("violations"), JsonValue::Array(viols)),
        ])
        .to_json()
    }
}

fn apply_toml_metrics_table(tbl: &BTreeMap<String, TomlValue>, out: &mut MetricsCeilings) {
    let read_usize = |k: &str| {
        tbl.get(k)
            .and_then(TomlValue::as_i64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
    };
    let read_f64 = |k: &str| {
        tbl.get(k)
            .and_then(TomlValue::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    if let Some(v) = read_usize("max_cognitive") {
        out.max_cognitive = Some(v);
    }
    if let Some(v) = read_usize("max_cyclomatic") {
        out.max_cyclomatic = Some(v);
    }
    if let Some(v) = read_f64("max_halstead_volume") {
        out.max_halstead_volume = Some(v);
    }
    if let Some(v) = read_f64("max_halstead_difficulty") {
        out.max_halstead_difficulty = Some(v);
    }
    if let Some(v) = read_f64("max_halstead_bugs") {
        out.max_halstead_bugs = Some(v);
    }
    if let Some(v) = read_f64("max_halstead_effort") {
        out.max_halstead_effort = Some(v);
    }
    if let Some(v) = read_usize("max_nesting") {
        out.max_nesting = Some(v);
    }
    if let Some(v) = read_usize("max_params") {
        out.max_params = Some(v);
    }
    if let Some(v) = read_usize("max_lcom4") {
        out.max_lcom4 = Some(v);
    }
    if let Some(v) = read_usize("max_fanout") {
        out.max_fanout = Some(v);
    }
}

#[must_use]
pub fn load_metrics_ceilings(root: &Path, cli: &MetricsCeilingsOverride) -> MetricsCeilings {
    let mut out = MetricsCeilings::default();
    for rel in [THRESHOLDS_REL, "ratchet.toml"] {
        if let Ok(raw) = fs::read_to_string(root.join(rel))
            && let Ok(parsed) = parse_toml(&raw)
        {
            if let Some(tbl) = parsed
                .get("ceilings")
                .and_then(TomlValue::as_table)
                .and_then(|c| c.get("thresholds"))
                .and_then(TomlValue::as_table)
            {
                apply_toml_metrics_table(tbl, &mut out);
            }
            if let Some(tbl) = parsed.get("metrics").and_then(TomlValue::as_table) {
                apply_toml_metrics_table(tbl, &mut out);
            }
        }
    }
    if let Some(v) = cli.max_cognitive {
        out.max_cognitive = Some(v);
    }
    if let Some(v) = cli.max_cyclomatic {
        out.max_cyclomatic = Some(v);
    }
    if let Some(v) = cli.max_halstead_volume {
        out.max_halstead_volume = Some(v);
    }
    if let Some(v) = cli.max_halstead_difficulty {
        out.max_halstead_difficulty = Some(v);
    }
    if let Some(v) = cli.max_halstead_bugs {
        out.max_halstead_bugs = Some(v);
    }
    if let Some(v) = cli.max_halstead_effort {
        out.max_halstead_effort = Some(v);
    }
    if let Some(v) = cli.max_nesting {
        out.max_nesting = Some(v);
    }
    if let Some(v) = cli.max_params {
        out.max_params = Some(v);
    }
    if let Some(v) = cli.max_lcom4 {
        out.max_lcom4 = Some(v);
    }
    if let Some(v) = cli.max_fanout {
        out.max_fanout = Some(v);
    }
    out
}

struct ExtractedFn<'a> {
    name: &'a str,
    receiver_type: Option<&'a str>,
    line: u32,
    params: usize,
    sig_tokens: &'a [Token<'a>],
    body_tokens: &'a [Token<'a>],
}

fn count_params(lang: SourceLang, param_tokens: &[Token<'_>]) -> usize {
    if param_tokens.is_empty() {
        return 0;
    }
    let mut depth = 0usize;
    let mut seg_start = 0usize;
    let mut count = 0usize;
    for (idx, tok) in param_tokens.iter().enumerate() {
        match tok.kind {
            TokKind::OpenParen | TokKind::OpenBracket | TokKind::OpenBrace => depth += 1,
            TokKind::CloseParen | TokKind::CloseBracket | TokKind::CloseBrace => {
                depth = depth.saturating_sub(1);
            }
            TokKind::Op if tok.text == "<" => depth += 1,
            TokKind::Op if tok.text == ">" => depth = depth.saturating_sub(1),
            TokKind::Op if matches!(tok.text, ">>" | ">>=") => depth = depth.saturating_sub(2),
            TokKind::Comma if depth == 0 => {
                if is_counted_param_segment(lang, &param_tokens[seg_start..idx]) {
                    count += 1;
                }
                seg_start = idx + 1;
            }
            _ => {}
        }
    }
    if is_counted_param_segment(lang, &param_tokens[seg_start..]) {
        count += 1;
    }
    count
}

fn is_counted_param_segment(lang: SourceLang, seg: &[Token<'_>]) -> bool {
    if seg.is_empty() {
        return false;
    }
    if lang == SourceLang::Rust {
        let stripped: Vec<&str> = seg
            .iter()
            .map(|t| t.text)
            .filter(|&t| t != "&" && t != "mut")
            .collect();
        if stripped.first().copied() == Some("self") {
            return false;
        }
    } else if lang == SourceLang::Python {
        if seg.len() == 1 && matches!(seg[0].text, "self" | "cls" | "*" | "/") {
            return false;
        }
        if matches!(seg[0].text, "self" | "cls")
            && seg.get(1).is_some_and(|t| t.kind == TokKind::Colon)
        {
            return false;
        }
    } else if lang == SourceLang::TsJs && seg.first().is_some_and(|t| t.text == "this") {
        return false;
    }
    true
}

fn skip_angles(tokens: &[Token<'_>], start: usize) -> usize {
    if tokens.get(start).map(|t| t.text) != Some("<") {
        return start;
    }
    let mut depth = 0usize;
    let mut i = start;
    while i < tokens.len() {
        if tokens[i].text == "<" {
            depth += 1;
        } else if tokens[i].text == ">" {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i + 1;
            }
        } else if tokens[i].text == ">>" {
            depth = depth.saturating_sub(2);
            if depth == 0 {
                return i + 1;
            }
        } else if matches!(tokens[i].kind, TokKind::OpenBrace | TokKind::Semi) {
            return i;
        }
        i += 1;
    }
    i
}

fn parse_rust_impl_target<'a>(
    tokens: &'a [Token<'a>],
    impl_idx: usize,
) -> Option<(usize, &'a str)> {
    let mut j = skip_angles(tokens, impl_idx + 1);
    let mut last_ident: Option<&'a str> = None;
    while j < tokens.len() {
        match tokens[j].kind {
            TokKind::OpenBrace => {
                let end = skip_balanced(tokens, j, TokKind::OpenBrace, TokKind::CloseBrace);
                return last_ident.map(|t| (end, t));
            }
            TokKind::Semi => return None,
            TokKind::Op if tokens[j].text == "<" => {
                j = skip_angles(tokens, j);
                continue;
            }
            TokKind::Ident if tokens[j].text == "where" => {
                while j < tokens.len() && tokens[j].kind != TokKind::OpenBrace {
                    j += 1;
                }
                continue;
            }
            TokKind::Ident if tokens[j].text == "for" => {
                last_ident = None;
            }
            TokKind::Ident => {
                last_ident = Some(tokens[j].text);
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn extract_rust_or_go_fn<'a>(
    lang: SourceLang,
    tokens: &'a [Token<'a>],
    idx: usize,
    active_owner: Option<&'a str>,
) -> Option<(ExtractedFn<'a>, usize)> {
    let mut j = idx + 1;
    let mut recv = active_owner;
    if lang == SourceLang::Go && tokens.get(j).is_some_and(|t| t.kind == TokKind::OpenParen) {
        let after_recv = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
        recv = inner_span(tokens, j, after_recv, TokKind::CloseParen)
            .iter()
            .rev()
            .find(|t| t.kind == TokKind::Ident)
            .map(|t| t.text);
        j = after_recv;
    }
    let name_tok = tokens.get(j).filter(|t| t.kind == TokKind::Ident)?;
    j += 1;
    if lang == SourceLang::Rust {
        j = skip_angles(tokens, j);
    } else if tokens
        .get(j)
        .is_some_and(|t| t.kind == TokKind::OpenBracket)
    {
        j = skip_balanced(tokens, j, TokKind::OpenBracket, TokKind::CloseBracket);
    }
    if tokens.get(j).map(|t| t.kind) != Some(TokKind::OpenParen) {
        return None;
    }
    let after_params = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
    let params = count_params(
        lang,
        inner_span(tokens, j, after_params, TokKind::CloseParen),
    );
    let mut k = after_params;
    while k < tokens.len() {
        match tokens[k].kind {
            TokKind::Semi => return None,
            TokKind::OpenBrace => {
                let end = skip_balanced(tokens, k, TokKind::OpenBrace, TokKind::CloseBrace);
                return Some((
                    ExtractedFn {
                        name: name_tok.text,
                        receiver_type: recv,
                        line: tokens[idx].line,
                        params,
                        sig_tokens: &tokens[idx..k],
                        body_tokens: inner_span(tokens, k, end, TokKind::CloseBrace),
                    },
                    end,
                ));
            }
            TokKind::OpenParen => {
                k = skip_balanced(tokens, k, TokKind::OpenParen, TokKind::CloseParen);
            }
            TokKind::OpenBracket => {
                k = skip_balanced(tokens, k, TokKind::OpenBracket, TokKind::CloseBracket);
            }
            _ => k += 1,
        }
    }
    None
}

fn extract_py_fn<'a>(
    tokens: &'a [Token<'a>],
    idx: usize,
    active_owner: Option<&'a str>,
) -> Option<(ExtractedFn<'a>, usize)> {
    let name_tok = tokens.get(idx + 1).filter(|t| t.kind == TokKind::Ident)?;
    if tokens.get(idx + 2).map(|t| t.kind) != Some(TokKind::OpenParen) {
        return None;
    }
    let after_params = skip_balanced(tokens, idx + 2, TokKind::OpenParen, TokKind::CloseParen);
    let params = count_params(
        SourceLang::Python,
        inner_span(tokens, idx + 2, after_params, TokKind::CloseParen),
    );
    let mut k = after_params;
    while k < tokens.len() && tokens[k].kind != TokKind::Colon {
        k += 1;
    }
    let body_start = k + 1;
    if tokens.get(body_start).map(|t| t.kind) == Some(TokKind::OpenBrace) {
        let end = skip_balanced(tokens, body_start, TokKind::OpenBrace, TokKind::CloseBrace);
        Some((
            ExtractedFn {
                name: name_tok.text,
                receiver_type: active_owner,
                line: tokens[idx].line,
                params,
                sig_tokens: &tokens[idx..=k],
                body_tokens: inner_span(tokens, body_start, end, TokKind::CloseBrace),
            },
            end,
        ))
    } else if body_start < tokens.len() {
        let def_line = tokens[idx].line;
        let mut end = body_start;
        while end < tokens.len() && tokens[end].line == def_line {
            end += 1;
        }
        Some((
            ExtractedFn {
                name: name_tok.text,
                receiver_type: active_owner,
                line: def_line,
                params,
                sig_tokens: &tokens[idx..=k],
                body_tokens: &tokens[body_start..end],
            },
            end,
        ))
    } else {
        None
    }
}

fn skip_ts_return_annotation(tokens: &[Token<'_>], start: usize, stop_at_fat_arrow: bool) -> usize {
    if tokens.get(start).map(|t| t.kind) != Some(TokKind::Colon) {
        return start;
    }
    let mut k = start + 1;
    let mut angle_depth = 0usize;
    while k < tokens.len() {
        match tokens[k].kind {
            TokKind::OpenParen => {
                k = skip_balanced(tokens, k, TokKind::OpenParen, TokKind::CloseParen);
            }
            TokKind::OpenBracket => {
                k = skip_balanced(tokens, k, TokKind::OpenBracket, TokKind::CloseBracket);
            }
            TokKind::OpenBrace => {
                let continues_type = angle_depth > 0
                    || k == start + 1
                    || matches!(tokens[k - 1].text, "|" | "&" | "=>");
                if !continues_type {
                    return k;
                }
                k = skip_balanced(tokens, k, TokKind::OpenBrace, TokKind::CloseBrace);
            }
            TokKind::Op if tokens[k].text == "<" => {
                angle_depth += 1;
                k += 1;
            }
            TokKind::Op if tokens[k].text == ">" => {
                angle_depth = angle_depth.saturating_sub(1);
                k += 1;
            }
            TokKind::Op if matches!(tokens[k].text, ">>" | ">>=") => {
                angle_depth = angle_depth.saturating_sub(2);
                k += 1;
            }
            TokKind::FatArrow if stop_at_fat_arrow && angle_depth == 0 => return k,
            TokKind::Semi if angle_depth == 0 => return k,
            _ => k += 1,
        }
    }
    k
}

fn extract_ts_arrow_var_fn<'a>(
    tokens: &'a [Token<'a>],
    idx: usize,
    active_owner: Option<&'a str>,
) -> Option<(ExtractedFn<'a>, usize)> {
    let name_tok = tokens.get(idx + 1).filter(|t| t.kind == TokKind::Ident)?;
    let mut j = idx + 2;
    if tokens.get(j).map(|t| t.kind) == Some(TokKind::Colon) {
        while j < tokens.len() && tokens[j].text != "=" && tokens[j].kind != TokKind::Semi {
            j += 1;
        }
    }
    if tokens.get(j).map(|t| t.text) != Some("=") {
        return None;
    }
    j += 1;
    if tokens.get(j).is_some_and(|t| t.text == "async") {
        j += 1;
    }
    j = skip_angles(tokens, j);
    if tokens.get(j).map(|t| t.kind) != Some(TokKind::OpenParen) {
        return None;
    }
    let after_p = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
    let params = count_params(
        SourceLang::TsJs,
        inner_span(tokens, j, after_p, TokKind::CloseParen),
    );
    let k = skip_ts_return_annotation(tokens, after_p, true);
    if tokens.get(k).map(|t| t.kind) == Some(TokKind::FatArrow)
        && tokens.get(k + 1).map(|t| t.kind) == Some(TokKind::OpenBrace)
    {
        let end = skip_balanced(tokens, k + 1, TokKind::OpenBrace, TokKind::CloseBrace);
        return Some((
            ExtractedFn {
                name: name_tok.text,
                receiver_type: active_owner,
                line: tokens[idx].line,
                params,
                sig_tokens: &tokens[idx..=k],
                body_tokens: inner_span(tokens, k + 1, end, TokKind::CloseBrace),
            },
            end,
        ));
    }
    None
}

fn extract_ts_fn<'a>(
    tokens: &'a [Token<'a>],
    idx: usize,
    active_owner: Option<&'a str>,
) -> Option<(ExtractedFn<'a>, usize)> {
    let tok = &tokens[idx];
    if tok.text == "function" {
        let mut j = idx + 1;
        if tokens.get(j).is_some_and(|t| t.text == "*") {
            j += 1;
        }
        let name_tok = tokens.get(j).filter(|t| t.kind == TokKind::Ident)?;
        j = skip_angles(tokens, j + 1);
        if tokens.get(j).map(|t| t.kind) != Some(TokKind::OpenParen) {
            return None;
        }
        let after_p = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
        let params = count_params(
            SourceLang::TsJs,
            inner_span(tokens, j, after_p, TokKind::CloseParen),
        );
        let k = skip_ts_return_annotation(tokens, after_p, false);
        if tokens.get(k).map(|t| t.kind) == Some(TokKind::OpenBrace) {
            let end = skip_balanced(tokens, k, TokKind::OpenBrace, TokKind::CloseBrace);
            return Some((
                ExtractedFn {
                    name: name_tok.text,
                    receiver_type: active_owner,
                    line: tok.line,
                    params,
                    sig_tokens: &tokens[idx..k],
                    body_tokens: inner_span(tokens, k, end, TokKind::CloseBrace),
                },
                end,
            ));
        }
        return None;
    }
    if matches!(tok.text, "const" | "let" | "var") {
        return extract_ts_arrow_var_fn(tokens, idx, active_owner);
    }
    if active_owner.is_some()
        && tok.kind == TokKind::Ident
        && !matches!(
            tok.text,
            "if" | "for" | "while" | "switch" | "catch" | "return" | "new" | "super"
        )
    {
        let j = skip_angles(tokens, idx + 1);
        if tokens.get(j).map(|t| t.kind) == Some(TokKind::OpenParen) {
            let after_p = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
            let params = count_params(
                SourceLang::TsJs,
                inner_span(tokens, j, after_p, TokKind::CloseParen),
            );
            let k = skip_ts_return_annotation(tokens, after_p, false);
            if tokens.get(k).map(|t| t.kind) == Some(TokKind::OpenBrace) {
                let end = skip_balanced(tokens, k, TokKind::OpenBrace, TokKind::CloseBrace);
                return Some((
                    ExtractedFn {
                        name: tok.text,
                        receiver_type: active_owner,
                        line: tok.line,
                        params,
                        sig_tokens: &tokens[idx..k],
                        body_tokens: inner_span(tokens, k, end, TokKind::CloseBrace),
                    },
                    end,
                ));
            }
        }
    }
    None
}

fn extract_functions<'a>(lang: SourceLang, tokens: &'a [Token<'a>]) -> Vec<ExtractedFn<'a>> {
    let mut out = Vec::new();
    let mut owners: Vec<(usize, &'a str)> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        while owners.last().is_some_and(|(end, _)| i >= *end) {
            owners.pop();
        }
        let tok = &tokens[i];
        if lang == SourceLang::Rust && tok.text == "impl" {
            if let Some(owner) = parse_rust_impl_target(tokens, i) {
                owners.push(owner);
            }
            i += 1;
            continue;
        }
        if matches!(lang, SourceLang::TsJs | SourceLang::Python)
            && tok.text == "class"
            && let Some(cname) = tokens.get(i + 1).filter(|t| t.kind == TokKind::Ident)
        {
            let mut b = i + 2;
            while b < tokens.len() && tokens[b].kind != TokKind::OpenBrace {
                b += 1;
            }
            if b < tokens.len() {
                let end = skip_balanced(tokens, b, TokKind::OpenBrace, TokKind::CloseBrace);
                owners.push((end, cname.text));
            }
            i += 1;
            continue;
        }
        let active_owner = owners.last().map(|(_, o)| *o);
        let extracted = match lang {
            SourceLang::Rust if tok.text == "fn" => {
                extract_rust_or_go_fn(lang, tokens, i, active_owner)
            }
            SourceLang::Go if tok.text == "func" => {
                extract_rust_or_go_fn(lang, tokens, i, active_owner)
            }
            SourceLang::Python if tok.text == "def" => extract_py_fn(tokens, i, active_owner),
            SourceLang::TsJs => extract_ts_fn(tokens, i, active_owner),
            _ => None,
        };
        if let Some((efn, next_i)) = extracted {
            out.push(efn);
            i = next_i;
        } else {
            i += 1;
        }
    }
    out
}

fn is_operator_keyword(lang: SourceLang, word: &str) -> bool {
    const COMMON: &[&str] = &[
        "if", "else", "for", "while", "return", "break", "continue", "in", "as", "try", "const",
    ];
    if COMMON.contains(&word) {
        return true;
    }
    match lang {
        SourceLang::Rust => matches!(
            word,
            "match"
                | "loop"
                | "let"
                | "mut"
                | "ref"
                | "move"
                | "await"
                | "async"
                | "where"
                | "unsafe"
        ),
        SourceLang::TsJs => matches!(
            word,
            "switch"
                | "case"
                | "default"
                | "catch"
                | "finally"
                | "throw"
                | "let"
                | "var"
                | "await"
                | "async"
                | "typeof"
                | "instanceof"
                | "new"
                | "delete"
                | "yield"
        ),
        SourceLang::Python => matches!(
            word,
            "elif"
                | "match"
                | "case"
                | "except"
                | "finally"
                | "raise"
                | "and"
                | "or"
                | "not"
                | "is"
                | "with"
                | "yield"
                | "await"
                | "async"
                | "lambda"
                | "del"
                | "pass"
                | "assert"
        ),
        SourceLang::Go => matches!(
            word,
            "switch"
                | "select"
                | "case"
                | "default"
                | "defer"
                | "go"
                | "var"
                | "range"
                | "fallthrough"
        ),
    }
}

#[allow(clippy::cast_precision_loss)]
fn compute_halstead(lang: SourceLang, body: &[Token<'_>]) -> HalsteadMetrics {
    let mut ops_set: BTreeSet<&str> = BTreeSet::new();
    let mut opnds_set: BTreeSet<&str> = BTreeSet::new();
    let (mut n1_total, mut n2_total) = (0usize, 0usize);
    for tok in body {
        match tok.kind {
            TokKind::CloseParen | TokKind::CloseBracket | TokKind::CloseBrace => {}
            TokKind::Literal => {
                n2_total += 1;
                opnds_set.insert(tok.text);
            }
            TokKind::Ident => {
                if is_operator_keyword(lang, tok.text) {
                    n1_total += 1;
                    ops_set.insert(tok.text);
                } else {
                    n2_total += 1;
                    opnds_set.insert(tok.text);
                }
            }
            _ => {
                n1_total += 1;
                ops_set.insert(tok.text);
            }
        }
    }
    let (n1, n2) = (ops_set.len(), opnds_set.len());
    let vocab = n1 + n2;
    let length = n1_total + n2_total;
    let volume = if vocab > 0 {
        (length as f64) * (vocab as f64).log2()
    } else {
        0.0
    };
    let difficulty = if n2 > 0 {
        (n1 as f64 / 2.0) * (n2_total as f64 / n2 as f64)
    } else {
        0.0
    };
    let effort = difficulty * volume;
    let bugs = volume / 3000.0;
    HalsteadMetrics {
        distinct_operators: n1,
        distinct_operands: n2,
        total_operators: n1_total,
        total_operands: n2_total,
        vocabulary: vocab,
        length,
        volume: round_one_decimal(volume),
        difficulty: round_one_decimal(difficulty),
        effort: round_one_decimal(effort),
        bugs: round_four_decimals(bugs),
    }
}

fn find_next_open_brace(body: &[Token<'_>], from: usize) -> Option<usize> {
    let mut j = from;
    while j < body.len() {
        match body[j].kind {
            TokKind::OpenBrace => return Some(j),
            TokKind::Semi => return None,
            TokKind::OpenParen => {
                j = skip_balanced(body, j, TokKind::OpenParen, TokKind::CloseParen);
            }
            _ => j += 1,
        }
    }
    None
}

fn count_rust_match_non_wildcard_arms(
    body: &[Token<'_>],
    open_brace: usize,
    end_brace: usize,
) -> usize {
    let inner = inner_span(body, open_brace, end_brace, TokKind::CloseBrace);
    let mut depth = 0usize;
    let mut arm_start = 0usize;
    let mut arms = 0usize;
    for (idx, tok) in inner.iter().enumerate() {
        match tok.kind {
            TokKind::OpenBrace | TokKind::OpenParen | TokKind::OpenBracket => depth += 1,
            TokKind::CloseBrace | TokKind::CloseParen | TokKind::CloseBracket => {
                depth = depth.saturating_sub(1);
            }
            TokKind::FatArrow if depth == 0 => {
                let pat = &inner[arm_start..idx];
                let is_wildcard = pat.len() == 1 && pat[0].text == "_";
                if !is_wildcard {
                    arms += 1;
                }
            }
            TokKind::Comma if depth == 0 => {
                arm_start = idx + 1;
            }
            _ => {}
        }
        if depth == 0 && tok.kind == TokKind::CloseBrace {
            arm_start = idx + 1;
        }
    }
    arms
}

fn try_push_closure_nesting(
    lang: SourceLang,
    body: &[Token<'_>],
    i: usize,
    nest_ends: &mut Vec<usize>,
) {
    let tok = &body[i];
    if lang == SourceLang::TsJs
        && tok.kind == TokKind::FatArrow
        && body.get(i + 1).map(|t| t.kind) == Some(TokKind::OpenBrace)
    {
        nest_ends.push(skip_balanced(
            body,
            i + 1,
            TokKind::OpenBrace,
            TokKind::CloseBrace,
        ));
    } else if lang == SourceLang::Rust
        && tok.text == "|"
        && i > 0
        && (body[i - 1].text == "move"
            || matches!(body[i - 1].kind, TokKind::OpenParen | TokKind::Comma))
    {
        let mut k = i + 1;
        while k < body.len() && body[k].text != "|" && body[k].kind != TokKind::Semi {
            k += 1;
        }
        if body.get(k + 1).map(|t| t.kind) == Some(TokKind::OpenBrace) {
            nest_ends.push(skip_balanced(
                body,
                k + 1,
                TokKind::OpenBrace,
                TokKind::CloseBrace,
            ));
        }
    }
}

struct FnWalkState {
    cognitive: usize,
    cyclomatic: usize,
    max_nesting: usize,
    nest_ends: Vec<usize>,
}

fn handle_branch_keyword(
    lang: SourceLang,
    body: &[Token<'_>],
    i: usize,
    nesting: usize,
    st: &mut FnWalkState,
) -> bool {
    let word = body[i].text;
    if word == "if" {
        st.cyclomatic += 1;
        if i > 0 && body[i - 1].text == "else" {
            st.cognitive += 1;
        } else {
            st.cognitive += 1 + nesting;
            st.max_nesting = st.max_nesting.max(nesting + 1);
        }
        if let Some(b) = find_next_open_brace(body, i + 1) {
            st.nest_ends.push(skip_balanced(
                body,
                b,
                TokKind::OpenBrace,
                TokKind::CloseBrace,
            ));
        }
        return true;
    }
    if lang == SourceLang::Python && word == "elif" {
        st.cyclomatic += 1;
        st.cognitive += 1;
        if let Some(b) = find_next_open_brace(body, i + 1) {
            st.nest_ends.push(skip_balanced(
                body,
                b,
                TokKind::OpenBrace,
                TokKind::CloseBrace,
            ));
        }
        return true;
    }
    if word == "else" && body.get(i + 1).map(|t| t.text) != Some("if") {
        st.cognitive += 1;
        if let Some(b) = find_next_open_brace(body, i + 1) {
            st.nest_ends.push(skip_balanced(
                body,
                b,
                TokKind::OpenBrace,
                TokKind::CloseBrace,
            ));
        }
        return true;
    }
    if matches!(
        word,
        "for" | "while" | "loop" | "match" | "switch" | "select" | "catch" | "except"
    ) {
        if !matches!(word, "loop" | "match" | "switch" | "select") {
            st.cyclomatic += 1;
        }
        st.cognitive += 1 + nesting;
        st.max_nesting = st.max_nesting.max(nesting + 1);
        if let Some(b) = find_next_open_brace(body, i + 1) {
            let end = skip_balanced(body, b, TokKind::OpenBrace, TokKind::CloseBrace);
            if lang == SourceLang::Rust && word == "match" {
                st.cyclomatic += count_rust_match_non_wildcard_arms(body, b, end);
            }
            st.nest_ends.push(end);
        }
        return true;
    }
    false
}

fn compute_fn_metrics(lang: SourceLang, efn: &ExtractedFn<'_>) -> FunctionMetrics {
    let body = efn.body_tokens;
    let mut st = FnWalkState {
        cognitive: 0,
        cyclomatic: 1,
        max_nesting: 0,
        nest_ends: Vec::new(),
    };
    let mut is_recursive = false;
    let mut prev_logic_op: Option<&'static str> = None;

    for (i, tok) in body.iter().enumerate() {
        while st.nest_ends.last().is_some_and(|&end| i >= end) {
            st.nest_ends.pop();
        }
        let nesting = st.nest_ends.len();
        if matches!(
            tok.kind,
            TokKind::Semi | TokKind::OpenBrace | TokKind::CloseBrace
        ) {
            prev_logic_op = None;
        }
        let logic_op = match (lang, tok.text) {
            (_, "&&") | (SourceLang::Python, "and") => Some("&&"),
            (_, "||") | (SourceLang::Python, "or") => Some("||"),
            _ => None,
        };
        if let Some(op) = logic_op {
            st.cyclomatic += 1;
            if prev_logic_op != Some(op) {
                st.cognitive += 1;
                prev_logic_op = Some(op);
            }
            continue;
        }
        if handle_branch_keyword(lang, body, i, nesting, &mut st) {
            prev_logic_op = None;
            continue;
        }
        if matches!(lang, SourceLang::TsJs | SourceLang::Go | SourceLang::Python)
            && tok.text == "case"
        {
            let is_wildcard = body.get(i + 1).is_some_and(|t| t.text == "_")
                && body.get(i + 2).is_some_and(|t| t.kind == TokKind::Colon);
            if !is_wildcard {
                st.cyclomatic += 1;
            }
        } else if lang == SourceLang::TsJs
            && tok.text == "?"
            && body.get(i + 1).map(|t| t.kind) != Some(TokKind::Colon)
        {
            st.cyclomatic += 1;
            st.cognitive += 1 + nesting;
            st.max_nesting = st.max_nesting.max(nesting + 1);
        } else {
            try_push_closure_nesting(lang, body, i, &mut st.nest_ends);
        }
        if tok.kind == TokKind::Ident
            && tok.text == efn.name
            && body.get(i + 1).map(|t| t.kind) == Some(TokKind::OpenParen)
            && (i == 0
                || body[i - 1].text != "."
                || (i >= 2 && matches!(body[i - 2].text, "self" | "this" | "Self")))
        {
            is_recursive = true;
        }
    }
    if is_recursive {
        st.cognitive += 1;
    }
    FunctionMetrics {
        name: efn.name.to_owned(),
        line: efn.line,
        params: efn.params,
        cognitive: st.cognitive,
        cyclomatic: st.cyclomatic,
        max_nesting: st.max_nesting,
        halstead: compute_halstead(lang, body),
    }
}

fn collect_module_anchors<'a>(lang: SourceLang, tokens: &'a [Token<'a>]) -> BTreeSet<&'a str> {
    let mut anchors = BTreeSet::new();
    let mut brace_depth = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::OpenBrace => brace_depth += 1,
            TokKind::CloseBrace => brace_depth = brace_depth.saturating_sub(1),
            TokKind::Ident if brace_depth == 0 => {
                if matches!(
                    tokens[i].text,
                    "struct"
                        | "enum"
                        | "trait"
                        | "type"
                        | "interface"
                        | "class"
                        | "const"
                        | "static"
                ) && let Some(name) = tokens.get(i + 1).filter(|t| t.kind == TokKind::Ident)
                {
                    anchors.insert(name.text);
                } else if matches!(lang, SourceLang::TsJs | SourceLang::Go)
                    && matches!(tokens[i].text, "let" | "var")
                    && let Some(name) = tokens.get(i + 1).filter(|t| t.kind == TokKind::Ident)
                {
                    anchors.insert(name.text);
                } else if lang == SourceLang::Python
                    && tokens.get(i + 1).map(|t| t.text) == Some("=")
                {
                    anchors.insert(tokens[i].text);
                }
            }
            _ => {}
        }
        i += 1;
    }
    anchors
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn compute_lcom4(lang: SourceLang, tokens: &[Token<'_>], fns: &[ExtractedFn<'_>]) -> usize {
    if fns.len() < 2 {
        return fns.len();
    }
    let module_anchors = collect_module_anchors(lang, tokens);
    let mut fn_name_counts: HashMap<&str, usize> = HashMap::new();
    for f in fns {
        *fn_name_counts.entry(f.name).or_insert(0) += 1;
    }
    let unique_fns: BTreeSet<&str> = fn_name_counts
        .into_iter()
        .filter(|(_, c)| *c == 1)
        .map(|(n, _)| n)
        .collect();

    let mut parent: Vec<usize> = (0..fns.len()).collect();
    let mut owner_by_anchor: HashMap<String, usize> = HashMap::new();
    let mut link = |idx: usize, key: String, p: &mut [usize]| {
        if let Some(&other) = owner_by_anchor.get(&key) {
            let (ra, rb) = (uf_find(p, idx), uf_find(p, other));
            if ra != rb {
                p[ra] = rb;
            }
        } else {
            owner_by_anchor.insert(key, idx);
        }
    };

    for (idx, f) in fns.iter().enumerate() {
        if let Some(recv) = f.receiver_type {
            link(idx, format!("method:{recv}.{}", f.name), &mut parent);
        } else if unique_fns.contains(f.name) {
            link(idx, format!("fn:{}", f.name), &mut parent);
        }
        for tok in f.sig_tokens.iter().chain(f.body_tokens.iter()) {
            if tok.kind == TokKind::Ident {
                if module_anchors.contains(tok.text) && f.receiver_type != Some(tok.text) {
                    link(idx, format!("sym:{}", tok.text), &mut parent);
                }
                if unique_fns.contains(tok.text) && tok.text != f.name {
                    link(idx, format!("fn:{}", tok.text), &mut parent);
                }
            }
        }
        for k in 0..f.body_tokens.len().saturating_sub(2) {
            if matches!(f.body_tokens[k].text, "self" | "this")
                && f.body_tokens[k + 1].text == "."
                && f.body_tokens[k + 2].kind == TokKind::Ident
            {
                let prefix = f.receiver_type.unwrap_or("_");
                let kind = if f.body_tokens.get(k + 3).map(|t| t.kind) == Some(TokKind::OpenParen) {
                    "method"
                } else {
                    "field"
                };
                link(
                    idx,
                    format!("{kind}:{prefix}.{}", f.body_tokens[k + 2].text),
                    &mut parent,
                );
            }
        }
    }
    let roots: BTreeSet<usize> = (0..fns.len()).map(|i| uf_find(&mut parent, i)).collect();
    roots.len()
}

fn collect_rust_use_roots(tokens: &[Token<'_>], i: usize, roots: &mut BTreeSet<String>) -> usize {
    let mut j = i + 1;
    if tokens.get(j).map(|t| t.kind) == Some(TokKind::DoubleColon) {
        j += 1;
    }
    let Some(first) = tokens.get(j).filter(|t| t.kind == TokKind::Ident) else {
        return j;
    };
    let seg0 = first.text;
    j += 1;
    if tokens.get(j).map(|t| t.kind) != Some(TokKind::DoubleColon) {
        roots.insert(seg0.to_owned());
        while j < tokens.len() && tokens[j].kind != TokKind::Semi {
            j += 1;
        }
        return j + 1;
    }
    j += 1;
    if tokens.get(j).map(|t| t.kind) == Some(TokKind::OpenBrace) {
        let end = skip_balanced(tokens, j, TokKind::OpenBrace, TokKind::CloseBrace);
        let inner = inner_span(tokens, j, end, TokKind::CloseBrace);
        let mut depth = 0usize;
        let mut at_start = true;
        for tok in inner {
            match tok.kind {
                TokKind::OpenBrace => depth += 1,
                TokKind::CloseBrace => depth = depth.saturating_sub(1),
                TokKind::Comma if depth == 0 => at_start = true,
                TokKind::Ident if depth == 0 && at_start => {
                    at_start = false;
                    if tok
                        .text
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_lowercase())
                        && tok.text != "self"
                    {
                        roots.insert(format!("{seg0}::{}", tok.text));
                    } else {
                        roots.insert(seg0.to_owned());
                    }
                }
                _ => {}
            }
        }
        return end;
    }
    if let Some(second) = tokens.get(j).filter(|t| t.kind == TokKind::Ident)
        && second
            .text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase())
    {
        roots.insert(format!("{seg0}::{}", second.text));
    } else {
        roots.insert(seg0.to_owned());
    }
    while j < tokens.len() && tokens[j].kind != TokKind::Semi {
        j += 1;
    }
    (j + 1).min(tokens.len())
}

fn compute_efferent_fanout(lang: SourceLang, tokens: &[Token<'_>]) -> usize {
    let mut roots: BTreeSet<String> = BTreeSet::new();
    let mut i = 0usize;
    while i < tokens.len() {
        match lang {
            SourceLang::Rust if tokens[i].text == "use" => {
                i = collect_rust_use_roots(tokens, i, &mut roots);
                continue;
            }
            SourceLang::TsJs if matches!(tokens[i].text, "import" | "export") => {
                let mut j = i + 1;
                while j < tokens.len()
                    && tokens[j].kind != TokKind::Semi
                    && tokens[j].line <= tokens[i].line + 6
                {
                    if tokens[j].text == "from"
                        && let Some(lit) = tokens.get(j + 1).filter(|t| t.kind == TokKind::Literal)
                    {
                        roots.insert(lit.text.trim_matches(['"', '\'', '`']).to_owned());
                        j += 2;
                        break;
                    } else if tokens[i].text == "import"
                        && j == i + 1
                        && tokens[j].kind == TokKind::Literal
                    {
                        roots.insert(tokens[j].text.trim_matches(['"', '\'', '`']).to_owned());
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
            SourceLang::Python if tokens[i].text == "from" => {
                let mut mod_name = String::new();
                let mut j = i + 1;
                while j < tokens.len()
                    && tokens[j].text != "import"
                    && tokens[j].line == tokens[i].line
                {
                    mod_name.push_str(tokens[j].text);
                    j += 1;
                }
                if !mod_name.is_empty() {
                    roots.insert(mod_name);
                }
                i = j + 1;
                continue;
            }
            SourceLang::Python if tokens[i].text == "import" => {
                let line = tokens[i].line;
                let mut j = i + 1;
                let mut cur = String::new();
                while j < tokens.len() && tokens[j].line == line {
                    if tokens[j].kind == TokKind::Comma {
                        if !cur.is_empty() {
                            roots.insert(std::mem::take(&mut cur));
                        }
                    } else if tokens[j].text == "as" {
                        j += 1;
                    } else if tokens[j].kind == TokKind::Ident || tokens[j].text == "." {
                        cur.push_str(tokens[j].text);
                    }
                    j += 1;
                }
                if !cur.is_empty() {
                    roots.insert(cur);
                }
                i = j;
                continue;
            }
            SourceLang::Go if tokens[i].text == "import" => {
                if tokens.get(i + 1).map(|t| t.kind) == Some(TokKind::OpenParen) {
                    let end = skip_balanced(tokens, i + 1, TokKind::OpenParen, TokKind::CloseParen);
                    for tok in inner_span(tokens, i + 1, end, TokKind::CloseParen) {
                        if tok.kind == TokKind::Literal {
                            roots.insert(tok.text.trim_matches(['"', '`']).to_owned());
                        }
                    }
                    i = end;
                    continue;
                } else if let Some(lit) = tokens.get(i + 1).and_then(|t| {
                    if t.kind == TokKind::Literal {
                        Some(t)
                    } else {
                        tokens.get(i + 2).filter(|t2| t2.kind == TokKind::Literal)
                    }
                }) {
                    roots.insert(lit.text.trim_matches(['"', '`']).to_owned());
                }
            }
            _ => {}
        }
        i += 1;
    }
    roots.len()
}

#[must_use]
pub fn analyze_source_metrics(rel_path: &str, lang: SourceLang, src: &str) -> FileMetrics {
    let raw_tokens = lex_source(lang, src);
    let product_tokens;
    let tokens: &[Token<'_>] = if lang == SourceLang::Rust {
        product_tokens = strip_rust_cfg_test_tokens(&raw_tokens);
        &product_tokens
    } else {
        &raw_tokens
    };
    let extracted = extract_functions(lang, tokens);
    let functions: Vec<FunctionMetrics> = extracted
        .iter()
        .map(|efn| compute_fn_metrics(lang, efn))
        .collect();
    let lcom4 = compute_lcom4(lang, tokens, &extracted);
    let efferent_fanout = compute_efferent_fanout(lang, tokens);
    let peak_cognitive = functions.iter().map(|f| f.cognitive).max().unwrap_or(0);
    let total_cognitive = functions.iter().map(|f| f.cognitive).sum();
    FileMetrics {
        path: rel_path.to_owned(),
        language: lang.as_str(),
        functions,
        lcom4,
        efferent_fanout,
        peak_cognitive,
        total_cognitive,
    }
}

#[derive(Clone, Copy)]
struct ViolationLoc<'a> {
    path: &'a str,
    line: u32,
    symbol: &'a str,
}

fn check_usize_limit(
    loc: ViolationLoc<'_>,
    metric: &'static str,
    label: &str,
    actual: usize,
    ceiling: Option<usize>,
    violations: &mut Vec<MetricViolation>,
) {
    if let Some(max) = ceiling
        && actual > max
    {
        violations.push(MetricViolation {
            path: loc.path.to_owned(),
            line: loc.line,
            symbol: loc.symbol.to_owned(),
            metric,
            detail: format!("{label} {actual} exceeds ceiling {max}"),
        });
    }
}

fn check_f64_limit(
    loc: ViolationLoc<'_>,
    metric: &'static str,
    label: &str,
    actual: f64,
    ceiling: Option<f64>,
    violations: &mut Vec<MetricViolation>,
) {
    if let Some(max) = ceiling
        && actual > max
    {
        violations.push(MetricViolation {
            path: loc.path.to_owned(),
            line: loc.line,
            symbol: loc.symbol.to_owned(),
            metric,
            detail: format!("{label} {actual:.3} exceeds ceiling {max:.3}"),
        });
    }
}

fn check_file_ceilings(
    fm: &FileMetrics,
    ceilings: &MetricsCeilings,
    violations: &mut Vec<MetricViolation>,
) {
    for func in &fm.functions {
        let loc = ViolationLoc {
            path: &fm.path,
            line: func.line,
            symbol: &func.name,
        };
        for (metric, label, actual, max) in [
            (
                "cognitive_complexity",
                "cognitive complexity",
                func.cognitive,
                ceilings.max_cognitive,
            ),
            (
                "cyclomatic_complexity",
                "cyclomatic complexity",
                func.cyclomatic,
                ceilings.max_cyclomatic,
            ),
            (
                "max_nesting",
                "max nesting depth",
                func.max_nesting,
                ceilings.max_nesting,
            ),
            (
                "max_params",
                "parameter count",
                func.params,
                ceilings.max_params,
            ),
        ] {
            check_usize_limit(loc, metric, label, actual, max, violations);
        }
        for (metric, label, actual, max) in [
            (
                "halstead_volume",
                "Halstead volume",
                func.halstead.volume,
                ceilings.max_halstead_volume,
            ),
            (
                "halstead_difficulty",
                "Halstead difficulty",
                func.halstead.difficulty,
                ceilings.max_halstead_difficulty,
            ),
            (
                "halstead_bugs",
                "Halstead delivered bug estimate",
                func.halstead.bugs,
                ceilings.max_halstead_bugs,
            ),
            (
                "halstead_effort",
                "Halstead effort",
                func.halstead.effort,
                ceilings.max_halstead_effort,
            ),
        ] {
            check_f64_limit(loc, metric, label, actual, max, violations);
        }
    }
    let mod_loc = ViolationLoc {
        path: &fm.path,
        line: 1,
        symbol: "<module>",
    };
    if fm.functions.len() >= 2 {
        check_usize_limit(
            mod_loc,
            "lcom4",
            "module LCOM4 cohesion",
            fm.lcom4,
            ceilings.max_lcom4,
            violations,
        );
    }
    check_usize_limit(
        mod_loc,
        "efferent_fanout",
        "module efferent coupling (Ce fan-out)",
        fm.efferent_fanout,
        ceilings.max_fanout,
        violations,
    );
}

fn collect_metrics_targets(
    root: &Path,
    explicit_paths: &[PathBuf],
    include_tests: bool,
    test_globs: &[String],
) -> (Vec<(String, PathBuf, SourceLang)>, usize) {
    let mut raw_candidates: Vec<(String, PathBuf)> = Vec::new();
    if explicit_paths.is_empty() {
        for rel in list_workspace_files(root) {
            raw_candidates.push((rel.clone(), root.join(&rel)));
        }
    } else {
        for target in explicit_paths {
            let full = if target.is_absolute() {
                target.clone()
            } else {
                root.join(target)
            };
            if full.is_file() {
                let rel = full.strip_prefix(root).map_or_else(
                    |_| normalize_rel_path(&full.to_string_lossy()),
                    |p| normalize_rel_path(&p.to_string_lossy()),
                );
                raw_candidates.push((rel, full));
            } else if full.is_dir() {
                let mut walked = Vec::new();
                walk_files_recursive(&full, &mut walked);
                walked.sort();
                for child in walked {
                    let rel = child.strip_prefix(root).map_or_else(
                        |_| normalize_rel_path(&child.to_string_lossy()),
                        |p| normalize_rel_path(&p.to_string_lossy()),
                    );
                    raw_candidates.push((rel, child));
                }
            }
        }
    }
    let mut targets = Vec::new();
    let mut exempted = 0usize;
    for (rel, full) in raw_candidates {
        let Some(lang) = SourceLang::from_path(&rel) else {
            continue;
        };
        if !include_tests && is_product_exempt_test_path(&rel, test_globs) {
            exempted += 1;
            continue;
        }
        targets.push((rel, full, lang));
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0));
    targets.dedup_by(|a, b| a.0 == b.0);
    (targets, exempted)
}

fn compute_summary_stats(files: &[FileMetrics]) -> MetricSummaryStats {
    let mut stats = MetricSummaryStats::default();
    let mut bugs_list: Vec<f64> = Vec::new();
    let mut lcom_list: Vec<usize> = Vec::new();
    for fm in files {
        stats.peak_lcom4 = stats.peak_lcom4.max(fm.lcom4);
        if fm.functions.len() >= 2 {
            lcom_list.push(fm.lcom4);
        }
        stats.peak_fanout = stats.peak_fanout.max(fm.efferent_fanout);
        for f in &fm.functions {
            stats.peak_cognitive = stats.peak_cognitive.max(f.cognitive);
            stats.peak_cyclomatic = stats.peak_cyclomatic.max(f.cyclomatic);
            stats.peak_halstead_volume = stats.peak_halstead_volume.max(f.halstead.volume);
            stats.peak_halstead_difficulty =
                stats.peak_halstead_difficulty.max(f.halstead.difficulty);
            stats.peak_halstead_bugs = stats.peak_halstead_bugs.max(f.halstead.bugs);
            stats.peak_nesting = stats.peak_nesting.max(f.max_nesting);
            stats.peak_params = stats.peak_params.max(f.params);
            bugs_list.push(f.halstead.bugs);
        }
    }
    if !bugs_list.is_empty() {
        bugs_list.sort_by(f64::total_cmp);
        let idx = ((bugs_list.len() - 1) * 95) / 100;
        stats.p95_halstead_bugs = bugs_list[idx];
    }
    if !lcom_list.is_empty() {
        lcom_list.sort_unstable();
        let idx = ((lcom_list.len() - 1) * 95) / 100;
        stats.p95_lcom4 = lcom_list[idx];
    }
    stats
}

#[must_use]
pub fn evaluate_code_metrics(root: &Path, options: &MetricsOptions) -> MetricsReport {
    let ceilings = load_metrics_ceilings(root, &options.cli_ceilings);
    let test_globs = load_configured_test_globs(root);
    let (targets, exempted_files) =
        collect_metrics_targets(root, &options.paths, options.include_tests, &test_globs);

    let workers = thread::available_parallelism().map_or(4, |n| n.get().clamp(1, 8));
    let chunk_size = targets.len().div_ceil(workers).max(1);
    let mut files: Vec<FileMetrics> = thread::scope(|s| {
        let handles: Vec<_> = targets
            .chunks(chunk_size)
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|(rel, full, lang)| {
                            let src = fs::read_to_string(full).ok()?;
                            Some(analyze_source_metrics(rel, *lang, &src))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let mut violations = Vec::new();
    for fm in &files {
        check_file_ceilings(fm, &ceilings, &mut violations);
    }
    let scanned_functions = files.iter().map(|f| f.functions.len()).sum();
    let stats = compute_summary_stats(&files);
    let ok = options.report_only || violations.is_empty();
    MetricsReport {
        ok,
        scanned_files: files.len(),
        exempted_files,
        scanned_functions,
        ceilings,
        stats,
        files,
        violations,
    }
}

#[derive(Debug, Clone)]
pub struct HotspotOptions {
    pub base: Option<String>,
    pub top_n: usize,
    pub window: usize,
    pub min_commits: usize,
    pub min_complexity: usize,
    pub files: Vec<String>,
}

impl Default for HotspotOptions {
    fn default() -> Self {
        Self {
            base: None,
            top_n: 25,
            window: 120,
            min_commits: 1,
            min_complexity: 1,
            files: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotspotEntry {
    pub path: String,
    pub commits: usize,
    pub base_peak: usize,
    pub base_total: usize,
    pub score: usize,
}

#[derive(Debug, Clone)]
pub struct HotspotReport {
    pub ok: bool,
    pub base: Option<String>,
    pub hotspots: Vec<HotspotEntry>,
    pub checked_touched: usize,
    pub findings: Vec<String>,
}

impl HotspotReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        if self.findings.is_empty() {
            let _ = writeln!(
                out,
                "hotspot-complexity: green: {} hotspot(s) ranked; {} touched hotspot(s) held at or below base complexity",
                self.hotspots.len(),
                self.checked_touched
            );
        } else {
            for f in &self.findings {
                let _ = writeln!(out, "hotspot-complexity: red: {f}");
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let hs: Vec<JsonValue> = self
            .hotspots
            .iter()
            .map(|h| {
                JsonValue::Object(vec![
                    (String::from("path"), JsonValue::Str(h.path.clone())),
                    (String::from("commits"), JsonValue::U64(h.commits as u64)),
                    (
                        String::from("base_peak"),
                        JsonValue::U64(h.base_peak as u64),
                    ),
                    (
                        String::from("base_total"),
                        JsonValue::U64(h.base_total as u64),
                    ),
                    (String::from("score"), JsonValue::U64(h.score as u64)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("base"),
                self.base
                    .as_ref()
                    .map_or(JsonValue::Null, |b| JsonValue::Str(b.clone())),
            ),
            (
                String::from("checked_touched"),
                JsonValue::U64(self.checked_touched as u64),
            ),
            (String::from("hotspots"), JsonValue::Array(hs)),
            (String::from("findings"), json_strings(&self.findings)),
        ])
        .to_json()
    }
}

#[must_use]
pub fn evaluate_hotspot_complexity(root: &Path, options: &HotspotOptions) -> HotspotReport {
    let Some(base_ref) = resolve_base_commit(root, options.base.as_deref()) else {
        return HotspotReport {
            ok: true,
            base: None,
            hotspots: Vec::new(),
            checked_touched: 0,
            findings: Vec::new(),
        };
    };
    let test_globs = load_configured_test_globs(root);
    let win_s = options.window.to_string();
    let log_out = git_raw_output(
        root,
        &[
            "log",
            "--name-only",
            "--pretty=format:",
            "-n",
            &win_s,
            &base_ref,
        ],
    )
    .unwrap_or_default();
    let mut churn: BTreeMap<String, usize> = BTreeMap::new();
    for raw in log_out.lines() {
        let rel = normalize_rel_path(raw.trim());
        if rel != "."
            && SourceLang::from_path(&rel).is_some()
            && !is_product_exempt_test_path(&rel, &test_globs)
        {
            *churn.entry(rel).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<HotspotEntry> = Vec::new();
    for (rel, commits) in churn {
        if commits >= options.min_commits
            && let Some(lang) = SourceLang::from_path(&rel)
            && let Some(base_src) = git_show_file(root, &base_ref, &rel)
        {
            let fm = analyze_source_metrics(&rel, lang, &base_src);
            if fm.total_cognitive >= options.min_complexity {
                ranked.push(HotspotEntry {
                    path: rel,
                    commits,
                    base_peak: fm.peak_cognitive,
                    base_total: fm.total_cognitive,
                    score: commits.saturating_mul(fm.total_cognitive),
                });
            }
        }
    }
    ranked.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
    ranked.truncate(options.top_n);

    let by_path: BTreeMap<&str, &HotspotEntry> =
        ranked.iter().map(|h| (h.path.as_str(), h)).collect();
    let candidates: Vec<String> = if options.files.is_empty() {
        git_changed_files(root, &base_ref)
    } else {
        options
            .files
            .iter()
            .map(|f| normalize_rel_path(f))
            .collect()
    };

    let mut checked_touched = 0usize;
    let mut findings = Vec::new();
    for rel in candidates {
        if let Some(hot) = by_path.get(rel.as_str())
            && let Some(lang) = SourceLang::from_path(&rel)
            && let Ok(head_src) = fs::read_to_string(root.join(&rel))
        {
            checked_touched += 1;
            let head_fm = analyze_source_metrics(&rel, lang, &head_src);
            if head_fm.peak_cognitive > hot.base_peak || head_fm.total_cognitive > hot.base_total {
                findings.push(format!(
                    "{rel}: hotspot complexity rose (peak {} -> {}, total {} -> {}, score={})",
                    hot.base_peak,
                    head_fm.peak_cognitive,
                    hot.base_total,
                    head_fm.total_cognitive,
                    hot.score
                ));
            }
        }
    }
    HotspotReport {
        ok: findings.is_empty(),
        base: Some(base_ref),
        hotspots: ranked,
        checked_touched,
        findings,
    }
}

#[derive(Debug, Clone)]
pub struct DiffClonesOptions {
    pub base: Option<String>,
    pub min_tokens: usize,
    pub paths: Vec<PathBuf>,
}

impl Default for DiffClonesOptions {
    fn default() -> Self {
        Self {
            base: None,
            min_tokens: 40,
            paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneFinding {
    pub path: String,
    pub line: u32,
    pub match_path: String,
    pub match_line: u32,
    pub min_tokens: usize,
}

#[derive(Debug, Clone)]
pub struct DiffClonesReport {
    pub ok: bool,
    pub base: Option<String>,
    pub changed_product_files: usize,
    pub findings: Vec<CloneFinding>,
}

impl DiffClonesReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        if self.findings.is_empty() {
            let _ = writeln!(
                out,
                "diff-clones: green: checked {} changed product file(s) with 0 newly introduced clones",
                self.changed_product_files
            );
        } else {
            for f in &self.findings {
                let _ = writeln!(
                    out,
                    "diff-clones: red: {}:{}: new-clone-introduced: duplicated >= {} tokens matching {}:{}",
                    f.path, f.line, f.min_tokens, f.match_path, f.match_line
                );
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let items: Vec<JsonValue> = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("path"), JsonValue::Str(f.path.clone())),
                    (String::from("line"), JsonValue::U64(u64::from(f.line))),
                    (
                        String::from("match_path"),
                        JsonValue::Str(f.match_path.clone()),
                    ),
                    (
                        String::from("match_line"),
                        JsonValue::U64(u64::from(f.match_line)),
                    ),
                    (
                        String::from("min_tokens"),
                        JsonValue::U64(f.min_tokens as u64),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("base"),
                self.base
                    .as_ref()
                    .map_or(JsonValue::Null, |b| JsonValue::Str(b.clone())),
            ),
            (
                String::from("changed_product_files"),
                JsonValue::U64(self.changed_product_files as u64),
            ),
            (String::from("findings"), JsonValue::Array(items)),
        ])
        .to_json()
    }
}

pub(crate) fn collect_added_lines_since_base(
    root: &Path,
    base_ref: &str,
) -> BTreeMap<String, BTreeSet<u32>> {
    let mut added: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let diff = git_raw_output(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--unified=0",
            "--no-renames",
            "--diff-filter=AMCR",
            base_ref,
        ],
    )
    .unwrap_or_default();
    let mut cur_path: Option<String> = None;
    let mut cur_line = 0u32;
    for line in diff.lines() {
        if let Some(p) = line.strip_prefix("+++ b/") {
            cur_path = Some(normalize_rel_path(p.trim()));
        } else if let Some(rest) = line.strip_prefix("@@ ")
            && let Some(idx) = rest.find(" +")
        {
            let tok = rest[idx + 2..].split_whitespace().next().unwrap_or("");
            let start_s = tok.split(',').next().unwrap_or(tok);
            cur_line = start_s.parse::<u32>().unwrap_or(0);
        } else if line.starts_with('+')
            && !line.starts_with("+++")
            && let Some(ref p) = cur_path
            && cur_line > 0
        {
            added.entry(p.clone()).or_default().insert(cur_line);
            cur_line += 1;
        }
    }
    let untracked =
        git_raw_output(root, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    for raw in untracked.lines() {
        let rel = normalize_rel_path(raw.trim());
        if rel != "."
            && let Ok(text) = fs::read_to_string(root.join(&rel))
        {
            let total = u32::try_from(text.lines().count()).unwrap_or(0);
            added.insert(rel, (1..=total).collect());
        }
    }
    added
}

fn hash_token_str(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

fn rolling_window_hashes(toks: &[(u32, String)], win: usize) -> Vec<u64> {
    const BASE: u64 = 0x9e37_79b1_85eb_ca87;
    if toks.len() < win || win == 0 {
        return Vec::new();
    }
    let mut pow = 1u64;
    for _ in 1..win {
        pow = pow.wrapping_mul(BASE);
    }
    let elem_hashes: Vec<u64> = toks.iter().map(|(_, s)| hash_token_str(s)).collect();
    let mut out = Vec::with_capacity(toks.len() - win + 1);
    let mut cur = 0u64;
    for &eh in &elem_hashes[..win] {
        cur = cur.wrapping_mul(BASE).wrapping_add(eh);
    }
    out.push(cur);
    for idx in win..elem_hashes.len() {
        let outgoing = elem_hashes[idx - win].wrapping_mul(pow);
        cur = cur
            .wrapping_sub(outgoing)
            .wrapping_mul(BASE)
            .wrapping_add(elem_hashes[idx]);
        out.push(cur);
    }
    out
}

#[must_use]
pub fn evaluate_diff_clones(root: &Path, options: &DiffClonesOptions) -> DiffClonesReport {
    let Some(base_ref) = resolve_base_commit(root, options.base.as_deref()) else {
        return DiffClonesReport {
            ok: true,
            base: None,
            changed_product_files: 0,
            findings: Vec::new(),
        };
    };
    let win = options.min_tokens.max(1);
    let test_globs = load_configured_test_globs(root);
    let (targets, _) = collect_metrics_targets(root, &options.paths, false, &test_globs);
    let mut added_by_path = collect_added_lines_since_base(root, &base_ref);
    let product_set: BTreeSet<&str> = targets.iter().map(|(r, _, _)| r.as_str()).collect();
    added_by_path.retain(|k, v| product_set.contains(k.as_str()) && !v.is_empty());
    if added_by_path.is_empty() {
        return DiffClonesReport {
            ok: true,
            base: Some(base_ref),
            changed_product_files: 0,
            findings: Vec::new(),
        };
    }

    let mut file_paths: Vec<String> = Vec::with_capacity(targets.len());
    let mut file_toks: Vec<Vec<(u32, String)>> = Vec::with_capacity(targets.len());
    let mut index: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();

    for (rel, full, lang) in &targets {
        let src = fs::read_to_string(full).unwrap_or_default();
        let raw_toks = lex_source(*lang, &src);
        let stripped;
        let active: &[Token<'_>] = if *lang == SourceLang::Rust {
            stripped = strip_rust_cfg_test_tokens(&raw_toks);
            &stripped
        } else {
            &raw_toks
        };
        let owned: Vec<(u32, String)> =
            active.iter().map(|t| (t.line, t.text.to_owned())).collect();
        let f_idx = file_paths.len();
        let hashes = rolling_window_hashes(&owned, win);
        for (t_idx, h) in hashes.into_iter().enumerate() {
            index.entry(h).or_default().push((f_idx, t_idx));
        }
        file_paths.push(rel.clone());
        file_toks.push(owned);
    }

    let mut findings = Vec::new();
    let mut seen_locs: BTreeSet<(usize, u32)> = BTreeSet::new();
    for (f_idx, rel) in file_paths.iter().enumerate() {
        let Some(changed_lines) = added_by_path.get(rel) else {
            continue;
        };
        let toks = &file_toks[f_idx];
        let hashes = rolling_window_hashes(toks, win);
        for (t_idx, h) in hashes.into_iter().enumerate() {
            let start_line = toks[t_idx].0;
            if seen_locs.contains(&(f_idx, start_line))
                || !toks[t_idx..t_idx + win]
                    .iter()
                    .any(|(ln, _)| changed_lines.contains(ln))
            {
                continue;
            }
            let matched = index.get(&h).and_then(|cands| {
                cands.iter().copied().find(|&(other_f, other_t)| {
                    !(other_f == f_idx && other_t.abs_diff(t_idx) < win)
                        && toks[t_idx..t_idx + win]
                            .iter()
                            .zip(&file_toks[other_f][other_t..other_t + win])
                            .all(|(a, b)| a.1 == b.1)
                })
            });
            if let Some((other_f, other_t)) = matched {
                seen_locs.insert((f_idx, start_line));
                findings.push(CloneFinding {
                    path: rel.clone(),
                    line: start_line,
                    match_path: file_paths[other_f].clone(),
                    match_line: file_toks[other_f][other_t].0,
                    min_tokens: win,
                });
            }
        }
    }

    DiffClonesReport {
        ok: findings.is_empty(),
        base: Some(base_ref),
        changed_product_files: added_by_path.len(),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_repo(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("rq-met-{tag}-{}-{ns}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let _ = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.name", "T"])
            .current_dir(&dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.email", "t@e"])
            .current_dir(&dir)
            .output();
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let _ = Command::new("git").args(args).current_dir(dir).output();
    }

    #[test]
    fn metrics_engine_computes_cognitive_cyclomatic_halstead_lcom4_and_fanout() {
        let rs_src = r#"
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, io::Read};
use crate::domain::OrderBook;

const FEE_BPS: i64 = 10;

pub struct Pricer {
    spread: i64,
}

impl Pricer {
    pub fn quote(&self, a: i64, b: i64) -> Result<i64, &'static str> {
        let v = checked(a)?;
        if v > 0 && b > 0 || v == -1 {
            match b {
                1 => Ok(v + self.spread + FEE_BPS),
                2 => {
                    let f = |x: i64| {
                        if x > 10 { x } else { 0 }
                    };
                    Ok(f(v))
                }
                _ => Ok(0),
            }
        } else if b == 0 {
            Ok(self.quote(a - 1, 1)?)
        } else {
            Ok(0)
        }
    }

    pub fn adjust(&mut self, delta: i64) {
        self.spread += delta + FEE_BPS;
    }
}

fn checked(v: i64) -> Result<i64, &'static str> {
    let Some(ok) = Some(v) else {
        return Err("none");
    };
    Ok(ok)
}

#[cfg(test)]
mod tests {
    #[test]
    fn huge_inline_test_is_stripped() {
        for i in 0..10 {
            if i > 1 && i < 9 || i == 5 {
                if i == 3 { assert_eq!(i, 3); }
            }
        }
    }
}
"#;
        let fm = analyze_source_metrics("src/pricer.rs", SourceLang::Rust, rs_src);
        assert_eq!(fm.functions.len(), 3);
        assert_eq!(fm.lcom4, 1);
        assert_eq!(fm.efferent_fanout, 4);
        let quote = fm.functions.iter().find(|f| f.name == "quote");
        assert!(quote.is_some_and(|q| q.params == 2 && q.cognitive >= 8 && q.cyclomatic >= 7));
        let checked_fn = fm.functions.iter().find(|f| f.name == "checked");
        assert!(checked_fn.is_some_and(|c| c.cognitive == 1 && c.cyclomatic == 1));
    }

    #[test]
    fn metrics_engine_supports_ts_python_go_and_catches_lcom4_and_halstead_golf() {
        let ts_src = "\
import { a } from './a';
import './side';
export { b } from './b';

const RATE = 2;
export class Svc {
    val = 1;
    compute(this: Svc, x: number, y?: number): number {
        const fn1 = (z: number) => {
            if (z > 0) { return z ? 1 : 0; }
            return 0;
        };
        switch (x) {
            case 1: return fn1(x) + this.val + RATE;
            default: return y ?? 0;
        }
    }
}
export function helper(n: number): number {
    return n + RATE;
}
export const arrowFn: (n: number) => number = async (n: number) => {
    while (n > 0) { n -= 1; }
    return n + helper(1);
};
";
        let ts_fm = analyze_source_metrics("src/svc.ts", SourceLang::TsJs, ts_src);
        assert_eq!(ts_fm.efferent_fanout, 3);
        assert!(ts_fm.functions.len() >= 3);

        let py_src = "\
import os, sys as system
from math import sqrt

LIMIT = 10

class Calc:
    def run(self, x: int, y: int, *, z: int = 1) -> int:
        if x > 0 and y > 0:
            return x + LIMIT
        elif x == 0:
            return int(sqrt(y))
        else:
            return z

def one_line(a): return a + LIMIT
";
        let py_fm = analyze_source_metrics("app/calc.py", SourceLang::Python, py_src);
        assert_eq!(py_fm.efferent_fanout, 3);
        assert_eq!(py_fm.functions.len(), 2);
        assert_eq!(py_fm.functions[0].params, 3);

        let go_src = "\
package main
import (
    \"fmt\"
    alias \"strings\"
)
type Worker struct { id int }
func (w *Worker) Run(a, b int) string {
    switch a {
    case 1:
        return alias.TrimSpace(fmt.Sprintf(\"%d\", b))
    default:
        return \"\"
    }
}
";
        let go_fm = analyze_source_metrics("pkg/w.go", SourceLang::Go, go_src);
        assert_eq!(go_fm.efferent_fanout, 2);
        assert_eq!(go_fm.functions.len(), 1);
        assert_eq!(go_fm.functions[0].params, 2);
    }

    #[test]
    fn metrics_ceilings_and_report_modes_flag_lcom4_and_halstead() {
        let dir = temp_repo("ceilings");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[ceilings.thresholds]\nmax_cognitive = 2\n[metrics]\nmax_cognitive = 1\nmax_cyclomatic = 1\nmax_halstead_volume = 10.0\nmax_halstead_difficulty = 1.0\nmax_halstead_bugs = 0.001\nmax_halstead_effort = 10.0\nmax_nesting = 1\nmax_params = 1\nmax_lcom4 = 1\nmax_fanout = 1\n",
        );
        let grab_bag = "\
use std::fs;
use std::io;
pub fn f1(a: i32, b: i32) -> i32 { if a > 0 { if b > 0 { a + b } else { a } } else { 0 } }
pub fn f2(x: i32) -> i32 { x * 2 }
pub fn f3(y: i32) -> i32 { y - 3 }
pub fn f4(z: i32) -> i32 { z / 4 }
";
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("tests"));
        let _ = fs::write(dir.join("src/bag.rs"), grab_bag);
        let _ = fs::write(dir.join("tests/exempt.rs"), grab_bag);
        let rep = evaluate_code_metrics(&dir, &MetricsOptions::default());
        assert!(!rep.ok);
        assert_eq!(rep.exempted_files, 1);
        assert_eq!(rep.stats.peak_lcom4, 4);
        assert!(rep.violations.len() >= 8);
        assert!(rep.format_text().contains("metrics: red:"));
        assert!(rep.to_json().contains("\"ok\":false"));

        let rep_only = evaluate_code_metrics(
            &dir,
            &MetricsOptions {
                paths: vec![dir.join("src/bag.rs")],
                include_tests: true,
                report_only: true,
                cli_ceilings: MetricsCeilingsOverride {
                    max_cognitive: Some(99),
                    max_cyclomatic: Some(99),
                    max_halstead_volume: Some(9999.0),
                    max_halstead_difficulty: Some(999.0),
                    max_halstead_bugs: Some(9.0),
                    max_halstead_effort: Some(999_999.0),
                    max_nesting: Some(9),
                    max_params: Some(9),
                    max_lcom4: Some(9),
                    max_fanout: Some(9),
                },
            },
        );
        assert!(rep_only.ok);
        assert!(rep_only.format_text().contains("metrics: green"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotspot_complexity_and_diff_clones_detect_regressions_and_exempt_tests() {
        let bare = std::env::temp_dir().join(format!("rq-hot-nogit-{}", std::process::id()));
        let _ = fs::create_dir_all(&bare);
        assert!(evaluate_hotspot_complexity(&bare, &HotspotOptions::default()).ok);
        assert!(evaluate_diff_clones(&bare, &DiffClonesOptions::default()).ok);
        let _ = fs::remove_dir_all(&bare);

        let dir = temp_repo("hot-clone");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("tests"));
        let base_fn = "\
pub fn alpha(x: i32, y: i32) -> i32 {
    if x > 0 {
        let mut acc = x + y;
        acc = acc * 2 + 1;
        acc = acc * 3 + 2;
        acc = acc * 4 + 3;
        acc = acc * 5 + 4;
        acc
    } else {
        0
    }
}
";
        let _ = fs::write(dir.join("src/a.rs"), base_fn);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "c1"]);

        let clean_clones = evaluate_diff_clones(&dir, &DiffClonesOptions::default());
        assert!(clean_clones.ok);
        assert!(clean_clones.format_text().contains("diff-clones: green:"));

        let grown_fn = "\
pub fn alpha(x: i32, y: i32) -> i32 {
    if x > 0 && y > 0 {
        if x > 10 {
            x + y
        } else {
            x
        }
    } else {
        0
    }
}
";
        let _ = fs::write(dir.join("src/a.rs"), grown_fn);
        let hot_red = evaluate_hotspot_complexity(
            &dir,
            &HotspotOptions {
                base: Some(String::from("HEAD")),
                ..HotspotOptions::default()
            },
        );
        assert!(!hot_red.ok);
        assert!(hot_red.format_text().contains("hotspot-complexity: red:"));
        assert!(hot_red.to_json().contains("\"ok\":false"));

        let _ = fs::write(dir.join("src/a.rs"), base_fn);
        let hot_green = evaluate_hotspot_complexity(
            &dir,
            &HotspotOptions {
                base: Some(String::from("HEAD")),
                files: vec![String::from("src/a.rs")],
                ..HotspotOptions::default()
            },
        );
        assert!(hot_green.ok);
        assert!(
            hot_green
                .format_text()
                .contains("hotspot-complexity: green:")
        );

        let _ = fs::write(dir.join("src/b.rs"), base_fn.replace("alpha", "beta"));
        let _ = fs::write(dir.join("tests/t.rs"), base_fn);
        let clone_red = evaluate_diff_clones(
            &dir,
            &DiffClonesOptions {
                base: Some(String::from("HEAD")),
                min_tokens: 20,
                paths: vec![],
            },
        );
        assert!(!clone_red.ok);
        assert!(clone_red.format_text().contains("new-clone-introduced"));
        assert!(clone_red.to_json().contains("\"ok\":false"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn metrics_generics_imports_and_multilang_syntax_edges() {
        let rs_gen = "\
use ::std::io;
use std as s;
use std::PathBuf;
use std::{self, PathBuf as P, fs, fmt::Display, collections::{BTreeMap, BTreeSet}};
use;

pub trait Tr<T> {
    fn decl(&self);
}
impl<T> Tr<Vec<T>> for Box<T> where T: Clone {
    fn decl(&self) {}
}
impl<'a, T> Tr<Result<Box<T>, Vec<Box<Vec<T>>>>> for &'a Vec<T> where T: Clone {
    fn decl(&self) {}
}
impl Tr<i32>;
pub fn broken_gen<T;
pub fn generic_fn<K, V>(map: BTreeMap<K, (V, [u8; 2])>,) -> usize where K: Ord, (V, i32): Sized {
    let f = (0..3).map(move |x| {
        if (x > 0) { x } else { 0 }
    });
    if 1 < 2;
    f.count() + map.len()
}
pub fn incomplete_branch() { if x }
pub fn incomplete_for() { for x }
pub fn empty_fn() {}
impl UnclosedEOF
";
        let rs_fm = analyze_source_metrics("src/gen.rs", SourceLang::Rust, rs_gen);
        assert!(rs_fm.efferent_fanout >= 4);
        assert!(
            rs_fm
                .functions
                .iter()
                .any(|f| f.name == "empty_fn" && f.halstead.volume == 0.0)
        );
        assert!(
            rs_fm
                .functions
                .iter()
                .any(|f| f.name == "generic_fn" && f.params == 1)
        );

        let ts_edges = "\
let uninit;
let shared = 1;
const num = 42;
const typedNotFn: number = 7;
const exprArrow = (x: number): number => x + 1;
const typedBlockArrow = (x: number): number => { return x + 1; };
declare function extDecl(a: number): void;
function* genFn<T>(x: T) {
    if (x) { yield x; }
}
class Boxed {
    m<T>(this: Boxed, a: T): T {
        return a;
    }
    decl(a: number): void;
    prop = new Boxed();
}
function incomplete<T
";
        let ts_fm = analyze_source_metrics("src/edges.ts", SourceLang::TsJs, ts_edges);
        assert!(ts_fm.functions.iter().any(|f| f.name == "genFn"));
        assert!(
            ts_fm
                .functions
                .iter()
                .any(|f| f.name == "m" && f.params == 1)
        );
    }

    #[test]
    fn metrics_python_and_go_syntax_edges() {
        let py_edges = "\
class C:
    def typed_self(self: object, x: int): return x
    def wild_match(cls: type, v: int):
        match v:
            case 1:
                return 1
            case _:
                return 0
def bad_syntax:
def eof_fn(a):";
        let py_fm = analyze_source_metrics("app/e.py", SourceLang::Python, py_edges);
        assert!(
            py_fm
                .functions
                .iter()
                .any(|f| f.name == "typed_self" && f.params == 1)
        );

        let go_edges = "\
package p
import \"fmt\"
import alias \"os\"
var globalCount = 1
func Gen[T any](xs []T) int {
    select {}
    return len(xs) + len(fmt.Sprint(alias.Args)) + globalCount
}
func DeclOnly(a int);
func Unclosed(a int)
";
        let go_fm = analyze_source_metrics("pkg/g.go", SourceLang::Go, go_edges);
        assert_eq!(go_fm.efferent_fanout, 2);
        assert!(
            go_fm
                .functions
                .iter()
                .any(|f| f.name == "Gen" && f.params == 1)
        );
    }

    #[test]
    fn hotspot_and_clone_filters_handle_explicit_dirs_tiny_files_and_same_file_clones() {
        let dir = temp_repo("edges-hc");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("README.md"), "doc\n");
        let _ = fs::write(dir.join("src/tiny.rs"), "pub fn t() {}\n");
        let _ = fs::write(
            dir.join("src/gone.rs"),
            "pub fn g(x: i32) -> i32 { if x > 0 { x } else { 0 } }\n",
        );
        let block = "let mut v = a + 1; v = v * 2 + 3; v = v * 4 + 5; v = v * 6 + 7; v";
        let _ = fs::write(
            dir.join("src/same.rs"),
            format!("pub fn f1(a: i32) -> i32 {{ {block} }}\n"),
        );
        let _ = fs::write(
            dir.join("src/same_a.rs"),
            "pub fn ga(x: i32) -> i32 { if x > 0 { x } else { 0 } }\n",
        );
        let _ = fs::write(
            dir.join("src/same_b.rs"),
            "pub fn gb(x: i32) -> i32 { if x > 0 { x } else { 0 } }\n",
        );
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "c1"]);

        let ext_dir = temp_repo("ext-outside");
        let _ = fs::write(ext_dir.join("out.ts"), "export const v = 1;\n");
        let dir_rep = evaluate_code_metrics(
            &dir,
            &MetricsOptions {
                paths: vec![
                    PathBuf::from("src"),
                    PathBuf::from("missing.rs"),
                    ext_dir.join("out.ts"),
                    ext_dir.clone(),
                ],
                ..MetricsOptions::default()
            },
        );
        let _ = fs::remove_dir_all(&ext_dir);
        assert_eq!(dir_rep.scanned_files, 6);

        let _ = fs::remove_file(dir.join("src/gone.rs"));
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "c2"]);
        let _ = fs::write(
            dir.join("src/ts_clone.ts"),
            "export function tc(a: number) { return a + 1; }\n",
        );
        let _ = fs::write(dir.join("src/empty_untracked.rs"), "");
        let _ = fs::write(
            dir.join("src/same.rs"),
            format!(
                "pub fn f1(a: i32) -> i32 {{ {block} }}\npub fn f2(a: i32) -> i32 {{ {block} }}\n"
            ),
        );

        let hot_filtered = evaluate_hotspot_complexity(
            &dir,
            &HotspotOptions {
                base: Some(String::from("HEAD")),
                min_commits: 2,
                ..HotspotOptions::default()
            },
        );
        assert_eq!(hot_filtered.hotspots.len(), 0);

        let hot_min_cx = evaluate_hotspot_complexity(
            &dir,
            &HotspotOptions {
                base: Some(String::from("HEAD")),
                min_commits: 1,
                min_complexity: 1,
                ..HotspotOptions::default()
            },
        );
        assert!(hot_min_cx.ok);

        let same_clones = evaluate_diff_clones(
            &dir,
            &DiffClonesOptions {
                base: Some(String::from("HEAD")),
                min_tokens: 15,
                paths: vec![],
            },
        );
        assert!(!same_clones.ok);
        assert_eq!(same_clones.findings[0].match_path, "src/same.rs");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn metrics_regression_rust_array_return_nested_generics_god_struct_lcom4_and_ts_object_returns()
    {
        let rs_arr_and_gen = "\
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    if !data.is_empty() {
        out[0] = data[0];
    }
    out
}

pub fn res_arr(a: Option<Vec<u8>>, b: u32, c: u32) -> Result<[u8; 32], &'static str> {
    if a.is_some() && b > c {
        Ok([0u8; 32])
    } else {
        Err(\"bad\")
    }
}
";
        let fm_rs = analyze_source_metrics("src/hash.rs", SourceLang::Rust, rs_arr_and_gen);
        assert_eq!(fm_rs.functions.len(), 2, "{:?}", fm_rs.functions);
        let sha = fm_rs.functions.iter().find(|f| f.name == "sha256");
        assert!(sha.is_some_and(|f| f.params == 1 && f.cognitive >= 1));
        let res = fm_rs.functions.iter().find(|f| f.name == "res_arr");
        assert!(res.is_some_and(|f| f.params == 3 && f.cognitive >= 2));

        let god_struct = "\
pub struct God {
    a: i32,
    b: i32,
    c: i32,
}

impl God {
    pub fn get_a(&self) -> i32 { self.a }
    pub fn set_a(&mut self, v: i32) { self.a = v; }
    pub fn get_b(&self) -> i32 { self.b }
    pub fn double_b(&self) -> i32 { self.get_b() * 2 }
    pub fn get_c(&self) -> i32 { self.c }
}
";
        let fm_god = analyze_source_metrics("src/god.rs", SourceLang::Rust, god_struct);
        assert_eq!(fm_god.functions.len(), 5);
        assert_eq!(fm_god.lcom4, 3);

        let ts_obj_returns = "\
export function f(x: number): { a: number } {
    if (x > 0) return { a: x };
    return { a: 0 };
}

export const arrowObj = (x: number): { a: number } => {
    if (x > 0) return { a: x };
    return { a: 0 };
};

export async function asyncObj(x: number): Promise<Array<{ a: number }>> {
    if (x > 0) return [{ a: x }];
    return [];
}

export async function singleGenericObj(x: number): Promise<{ a: number }> {
    if (x > 0) return { a: x };
    return { a: 0 };
}

export function unionObj(x: number): ({ a: number } | [number, { b: string }]) {
    if (x > 0) return { a: x };
    return [0, { b: \"\" }];
}

export function tupleObj(x: number): [number, { a: number }] | { a: number } {
    if (x > 0) return [x, { a: x }];
    return { a: 0 };
}

export function overloadDecl(x: number): number;

export class Boxed {
    unwrapVal(x: number): { a: number } {
        if (x > 0) return { a: x };
        return { a: 0 };
    }
}

export function truncated(x: number): number
";
        let ts_metrics = analyze_source_metrics("src/obj_ret.ts", SourceLang::TsJs, ts_obj_returns);
        for expected in [
            "f",
            "arrowObj",
            "asyncObj",
            "singleGenericObj",
            "unionObj",
            "tupleObj",
            "unwrapVal",
        ] {
            let found = ts_metrics.functions.iter().find(|f| f.name == expected);
            assert!(found.is_some_and(|f| f.cognitive > 0 && f.cyclomatic >= 2));
        }
    }

    #[test]
    fn truncated_eof_delimiters_never_panic() {
        for (path, lang, src) in [
            ("src/a.rs", SourceLang::Rust, "#["),
            ("src/a.rs", SourceLang::Rust, "#!["),
            ("src/a.rs", SourceLang::Rust, "fn f("),
            ("src/a.rs", SourceLang::Rust, "fn f() {"),
            ("src/a.rs", SourceLang::Rust, "fn f() { match x { ;"),
            ("src/a.rs", SourceLang::Rust, "use std::{"),
            (
                "src/a.rs",
                SourceLang::Rust,
                "#[test]\nfn t() {\n let Some(x) = f() else {",
            ),
            ("src/a.py", SourceLang::Python, "def ()"),
            ("src/a.py", SourceLang::Python, "def f("),
            ("src/a.py", SourceLang::Python, "def f():\n"),
            ("src/a.ts", SourceLang::TsJs, "const = () => {}"),
            ("src/a.ts", SourceLang::TsJs, "const f = ("),
            ("src/a.ts", SourceLang::TsJs, "const f = () => {"),
            ("src/a.ts", SourceLang::TsJs, "function () {}"),
            ("src/a.ts", SourceLang::TsJs, "function f("),
            ("src/a.ts", SourceLang::TsJs, "function f() {"),
            ("src/a.ts", SourceLang::TsJs, "class C { m("),
            ("src/a.ts", SourceLang::TsJs, "class C { m() {"),
            ("src/a.ts", SourceLang::TsJs, "class Foo"),
            (
                "src/a.ts",
                SourceLang::TsJs,
                "function f(x: number) { if (x > 0) return 1; else return 0; }",
            ),
            (
                "src/a.rs",
                SourceLang::Rust,
                "fn f(xs: Vec<i32>, a: bool, b: bool, c: bool) -> bool { let _ = xs.iter().map(|x| x + 1); a && b && c }\nimpl S { fn rec(&self) { self.rec(); } }\nfn dup() {}\nfn dup() {}",
            ),
            (
                "src/a.py",
                SourceLang::Python,
                "from import x\nimport , os ;,\n",
            ),
            (
                "src/a.py",
                SourceLang::Python,
                "def f(x):\n    if x == 1:\n        return 1\n    elif x == 2: return 2\n",
            ),
            ("src/a.go", SourceLang::Go, "import ("),
            ("src/a.go", SourceLang::Go, "package p\nimport\n"),
            ("src/a.go", SourceLang::Go, "func ("),
            ("src/a.go", SourceLang::Go, "func f("),
            ("src/a.go", SourceLang::Go, "func f() {"),
        ] {
            let _ = analyze_source_metrics(path, lang, src);
        }
        let mut ceilings = MetricsCeilings::default();
        apply_toml_metrics_table(&BTreeMap::new(), &mut ceilings);
        assert_eq!(ceilings.max_cognitive, Some(25));
        let empty_stats = compute_summary_stats(&[]);
        assert_eq!(empty_stats.peak_cognitive, 0);

        let dir = temp_repo("metrics-empty-toml-bin");
        let _ = fs::write(dir.join("ratchet.toml"), "[project]\nname = \"x\"\n");
        let loaded = load_metrics_ceilings(&dir, &MetricsCeilingsOverride::default());
        assert_eq!(loaded.max_cognitive, Some(25));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/bad.rs"), [0xffu8, 0xfeu8]);
        let bin_rep = evaluate_code_metrics(&dir, &MetricsOptions::default());
        assert!(bin_rep.ok);
        let added = collect_added_lines_since_base(&dir, "HEAD");
        assert_eq!(added.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
