#[allow(clippy::wildcard_imports)]
use super::*;
use crate::dst::TraceStep;
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandExecutor;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

const fn is_lean_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
}

fn match_lean_char_literal(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'\'') || (start > 0 && is_lean_ident_byte(bytes[start - 1])) {
        return None;
    }
    let rest = text.get(start + 1..)?;
    let first = rest.chars().next()?;
    if first == '\\' {
        let esc_rest = &rest[1..];
        let esc = esc_rest.chars().next()?;
        if esc == '\n' {
            return None;
        }
        if matches!(esc, 'x' | 'u') {
            let hex_len = if esc == 'x' { 2 } else { 4 };
            if esc_rest.len() > 1 + hex_len
                && esc_rest.as_bytes()[1..=hex_len]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
                && esc_rest.as_bytes()[1 + hex_len] == b'\''
            {
                return Some(start + 3 + hex_len + 1);
            }
        }
        let after_esc = start + 2 + esc.len_utf8();
        return (bytes.get(after_esc) == Some(&b'\'')).then_some(after_esc + 1);
    }
    if first == '\'' || first == '\n' {
        return None;
    }
    let after = start + 1 + first.len_utf8();
    (bytes.get(after) == Some(&b'\'')).then_some(after + 1)
}

#[must_use]
pub fn strip_lean_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut depth = 0_usize;
    let mut in_str = false;
    while i < bytes.len() {
        let ch = bytes[i];
        let nxt = bytes.get(i + 1).copied();
        if depth > 0 {
            if ch == b'/' && nxt == Some(b'-') {
                depth += 1;
                i += 2;
            } else if ch == b'-' && nxt == Some(b'/') {
                depth -= 1;
                i += 2;
            } else {
                if ch == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if in_str {
            let s = &text[i..];
            let c = s.chars().next().unwrap_or('\0');
            if c == '\\'
                && let Some(esc) = s[c.len_utf8()..].chars().next()
            {
                if esc == '\n' {
                    out.push('\n');
                }
                i += c.len_utf8() + esc.len_utf8();
                continue;
            }
            if c == '"' {
                out.push('"');
                in_str = false;
            } else if c == '\n' {
                out.push('\n');
            }
            i += c.len_utf8();
            continue;
        }
        if ch == b'\''
            && let Some(end) = match_lean_char_literal(text, i)
        {
            out.push_str("''");
            i = end;
        } else if ch == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if ch == b'/' && nxt == Some(b'-') {
            depth = 1;
            i += 2;
        } else if ch == b'-' && nxt == Some(b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else {
            let c = text[i..].chars().next().unwrap_or('\0');
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

fn strip_proof_comments(text: &str) -> Vec<(usize, String)> {
    let stripped = strip_lean_comments(text);
    stripped
        .lines()
        .enumerate()
        .map(|(idx, line)| (idx + 1, line.to_owned()))
        .collect()
}

pub(super) fn split_ident_words(line: &str) -> Vec<&str> {
    line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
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
            if matches!(*word, "sorry" | "admit" | "native_decide") {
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

fn is_lean_theorem_decl(trimmed: &str) -> bool {
    let mut rest = trimmed;
    while let Some(after) = rest
        .strip_prefix("private ")
        .or_else(|| rest.strip_prefix("protected "))
        .or_else(|| rest.strip_prefix("noncomputable "))
        .or_else(|| rest.strip_prefix("local "))
        .or_else(|| rest.strip_prefix("scoped "))
    {
        rest = after.trim_start();
    }
    rest.starts_with("theorem ") || rest.starts_with("lemma ")
}

fn is_trivial_lean_alias(cleaned: &str) -> bool {
    let t = cleaned.trim();
    if !(t.starts_with("theorem ") || t.starts_with("lemma ")) {
        return false;
    }
    let Some((_, rhs)) = t.split_once(":=") else {
        return false;
    };
    let body = rhs.trim();
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        && !matches!(body, "rfl" | "by" | "sorry" | "admit" | "native_decide")
}

pub(super) fn scan_lean_audit_escapes(rel_path: &str, text: &str) -> Vec<(UnknownReason, String)> {
    let mut findings = Vec::new();
    for (line_no, cleaned) in strip_proof_comments(text) {
        let trimmed = cleaned.trim();
        for word in split_ident_words(&cleaned) {
            if word == "axiom" {
                findings.push((
                    UnknownReason::ForbiddenAxiom,
                    format!(
                        "{rel_path}:{line_no}: forbidden custom 'axiom' declaration in Lean source"
                    ),
                ));
            } else if matches!(word, "sorry" | "admit" | "native_decide") {
                findings.push((
                    UnknownReason::ForbiddenAxiom,
                    format!(
                        "{rel_path}:{line_no}: forbidden Lean construct '{word}' in proof source"
                    ),
                ));
            }
        }
        if is_lean_theorem_decl(trimmed)
            && let Some((_, rhs)) = trimmed.split_once(":=")
            && matches!(rhs.trim(), "rfl" | "by rfl")
        {
            findings.push((
                UnknownReason::EmptyProperties,
                format!("{rel_path}:{line_no}: tautological Lean proof using 'rfl'"),
            ));
        } else if is_trivial_lean_alias(trimmed) {
            findings.push((
                UnknownReason::EmptyProperties,
                format!("{rel_path}:{line_no}: trivial Lean theorem alias"),
            ));
        }
    }
    findings
}

pub(super) fn parse_tlc_trace(model_name: &str, text: &str) -> Option<CounterexampleTrace> {
    let mut invariant: Option<String> = None;
    let mut steps: Vec<TraceStep> = Vec::new();
    let mut current_action: Option<String> = None;
    let mut current_state: BTreeMap<String, String> = BTreeMap::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((_, rest)) = trimmed.split_once("Invariant ")
            && let Some(inv_name) = rest.trim_end_matches('.').strip_suffix(" is violated")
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

fn verify_aeneas_zero_diff(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    prover_override: &str,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let Some(src_rel) = &model.aeneas_source else {
        return Ok(None);
    };
    let out_rel = model
        .aeneas_output
        .as_deref()
        .unwrap_or(model.spec.as_str());
    let committed_path = root.join(out_rel);
    let committed_text = fs::read_to_string(&committed_path).map_err(FormalError::from)?;
    let committed_name = committed_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Extracted.lean");

    let tmp = unique_formal_temp_dir("aeneas")?;
    let lean_out_dir = tmp.join("lean");
    fs::create_dir_all(&lean_out_dir).map_err(FormalError::from)?;
    let generated_file = lean_out_dir.join(committed_name);

    let extract_out = if prover_override.trim().is_empty() {
        let (charon_bin, aeneas_bin) = resolve_charon_and_aeneas(meta);
        let toolchain = if meta.charon_toolchain.is_empty() {
            "nightly-2026-11-25"
        } else {
            meta.charon_toolchain.as_str()
        };
        let llbc_path = tmp.join("extracted.llbc");
        let cmd = format!(
            "RUSTUP_TOOLCHAIN={} RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' {} rustc --preset=aeneas --dest-file {} -- --crate-name {} --crate-type lib --edition 2024 {} && {} -backend lean -use-lean-modules false -dest {} {}",
            shell_quote(toolchain),
            shell_quote(&charon_bin),
            shell_quote(&llbc_path.to_string_lossy()),
            shell_quote(&model.aeneas_crate_name),
            shell_quote(&root.join(src_rel).to_string_lossy()),
            shell_quote(&aeneas_bin),
            shell_quote(&lean_out_dir.to_string_lossy()),
            shell_quote(&llbc_path.to_string_lossy())
        );
        executor.run_shell(&cmd, root)
    } else {
        let cmd = format!(
            "export RATCHET_AENEAS_OUT_DIR={} RATCHET_AENEAS_OUT_FILE={}; {prover_override}",
            shell_quote(&lean_out_dir.to_string_lossy()),
            shell_quote(&generated_file.to_string_lossy())
        );
        executor.run_shell(&cmd, root)
    };

    if extract_out.exit_code != 0 {
        let _ = fs::remove_dir_all(&tmp);
        let detail = format!(
            "Charon/Aeneas extraction failed for '{}' (exit={})",
            model.name, extract_out.exit_code
        );
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("aeneas_extraction_failed"),
                detail: detail.clone(),
                witness: extract_out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("aeneas_extraction_failed")),
            trace: None,
            detail,
        }));
    }
    let generated_text = fs::read_to_string(&generated_file).unwrap_or_default();
    let _ = fs::remove_dir_all(&tmp);
    if generated_text != committed_text {
        let detail = format!("extracted Lean from '{src_rel}' diverged from committed '{out_rel}'");
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("aeneas_mir_drift"),
                detail: detail.clone(),
                witness: out_rel.to_owned(),
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("aeneas_mir_drift")),
            trace: None,
            detail,
        }));
    }
    Ok(None)
}

fn validate_lean_axiom_list(
    thm: &str,
    inner: &str,
    allowed: &BTreeSet<String>,
) -> Result<(), (UnknownReason, String)> {
    let disallowed: Vec<&str> = inner
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty() && !allowed.contains(*a))
        .collect();
    if !disallowed.is_empty() {
        return Err((
            UnknownReason::ForbiddenAxiom,
            format!("theorem '{thm}' depends on disallowed axioms {disallowed:?}"),
        ));
    }
    Ok(())
}

pub(super) fn parse_lean_axiom_output(
    output: &str,
    expected_theorems: &[String],
    allowed: &BTreeSet<String>,
) -> Result<(), (UnknownReason, String)> {
    let mut observed = BTreeSet::new();
    let mut pending: Option<(String, String)> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((thm, mut acc)) = pending.take() {
            if trimmed.starts_with('\'') {
                return Err((
                    UnknownReason::ForbiddenAxiom,
                    format!("unclosed axiom list for theorem '{thm}'"),
                ));
            }
            if let Some((before_close, after_close)) = trimmed.split_once(']') {
                if !after_close.trim().is_empty() {
                    return Err((
                        UnknownReason::ForbiddenAxiom,
                        format!("malformed axiom list for theorem '{thm}'"),
                    ));
                }
                acc.push(' ');
                acc.push_str(before_close);
                validate_lean_axiom_list(&thm, &acc, allowed)?;
                observed.insert(thm);
            } else {
                acc.push(' ');
                acc.push_str(trimmed);
                pending = Some((thm, acc));
            }
            continue;
        }
        let Some(after_quote) = trimmed.strip_prefix('\'') else {
            continue;
        };
        let Some((thm, rest)) = after_quote.split_once('\'') else {
            continue;
        };
        let rest = rest.trim();
        if rest == "does not depend on any axioms" {
            observed.insert(thm.to_owned());
        } else if let Some(list_part) = rest.strip_prefix("depends on axioms:") {
            let list_trimmed = list_part.trim();
            let Some(after_open) = list_trimmed.strip_prefix('[') else {
                return Err((
                    UnknownReason::ForbiddenAxiom,
                    format!("malformed axiom list for theorem '{thm}'"),
                ));
            };
            if let Some((inner, after_close)) = after_open.split_once(']') {
                if !after_close.trim().is_empty() {
                    return Err((
                        UnknownReason::ForbiddenAxiom,
                        format!("malformed axiom list for theorem '{thm}'"),
                    ));
                }
                validate_lean_axiom_list(thm, inner, allowed)?;
                observed.insert(thm.to_owned());
            } else {
                pending = Some((thm.to_owned(), after_open.to_owned()));
            }
        }
    }
    if let Some((thm, _)) = pending {
        return Err((
            UnknownReason::ForbiddenAxiom,
            format!("unclosed axiom list for theorem '{thm}'"),
        ));
    }
    let missing: Vec<&String> = expected_theorems
        .iter()
        .filter(|t| {
            let short = t.rsplit('.').next().unwrap_or(t.as_str());
            !observed.contains(t.as_str()) && !observed.contains(short)
        })
        .collect();
    if !missing.is_empty() {
        return Err((
            UnknownReason::EmptyProperties,
            format!("theorems missing from Lean #print axioms output: {missing:?}"),
        ));
    }
    Ok(())
}

fn extract_lean_theorem_names(cleaned: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in cleaned.lines() {
        let words = split_ident_words(line);
        for (idx, w) in words.iter().enumerate() {
            if matches!(*w, "theorem" | "lemma")
                && let Some(name) = words.get(idx + 1)
            {
                names.push((*name).to_owned());
            }
        }
    }
    names
}

pub(super) fn evaluate_lean_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    let sources: Vec<String> = if model.sources.is_empty() {
        vec![model.spec.clone()]
    } else {
        model.sources.clone()
    };
    let is_real_lean = sources.iter().any(|s| is_lean_extension(s)) || !model.theorems.is_empty();
    let effective_allowed: Vec<String> = if model.allowed_axioms.is_empty() && is_real_lean {
        DEFAULT_LEAN_AXIOMS
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    } else {
        model.allowed_axioms.clone()
    };

    let mut all_cleaned = String::new();
    for src_rel in &sources {
        let text = if src_rel == &model.spec {
            spec_text.to_owned()
        } else {
            fs::read_to_string(root.join(src_rel)).map_err(FormalError::from)?
        };
        let findings = scan_proof_text(&text, &effective_allowed);
        if !findings.is_empty() {
            return Ok(unknown_outcome(
                UnknownReason::ForbiddenAxiom,
                "proof_soundness",
                findings.join("; "),
            ));
        }
        all_cleaned.push_str(&strip_lean_comments(&text));
        all_cleaned.push('\n');
    }

    if let Some(a_fail) = verify_aeneas_zero_diff(root, meta, model, prover_override, executor)? {
        return Ok(a_fail);
    }

    if is_real_lean {
        let lean_res = run_lean_compiler_and_axioms(
            root,
            meta,
            model,
            &sources,
            &all_cleaned,
            &effective_allowed,
            prover_override,
            seed,
            executor,
        );
        if let Some(l_fail) = lean_res? {
            return Ok(l_fail);
        }
    } else if !model.differential_cmd.trim().is_empty() {
        let diff = executor.run_shell(&model.differential_cmd, root);
        if diff.exit_code != 0 {
            let detail = format!("differential check failed (exit={})", diff.exit_code);
            return Ok(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("differential_check"),
                    detail: detail.clone(),
                    witness: diff.stderr,
                },
                states_explored: 1,
                max_depth: 0,
                violated_invariant: Some(String::from("differential_check")),
                trace: None,
                detail,
            });
        }
    }

    let thm_count = if model.theorems.is_empty() {
        1
    } else {
        model.theorems.len()
    };
    let detail = format!("proved {thm_count} theorem(s) with zero escapes and approved axioms");
    Ok(BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: thm_count as u64,
            depth: 1,
            detail: detail.clone(),
        },
        states_explored: thm_count,
        max_depth: 1,
        violated_invariant: None,
        trace: None,
        detail,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_lean_compiler_and_axioms(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    sources: &[String],
    all_cleaned: &str,
    effective_allowed: &[String],
    prover_override: &str,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<Option<BfsOutcome>, FormalError> {
    let lean_bin = if !prover_override.trim().is_empty() && model.aeneas_source.is_none() {
        prover_override.to_owned()
    } else {
        resolve_lean_binary(meta)
    };
    let build_dir = unique_formal_temp_dir("lean-build")?;
    let build_str = shell_quote(&build_dir.to_string_lossy());
    let lean_q = shell_quote(&lean_bin);

    for src_rel in sources {
        let src_full = root.join(src_rel);
        let parent = src_full.parent().unwrap_or(root);
        let stem = src_full
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Proof");
        let olean = build_dir.join(format!("{stem}.olean"));
        let cmd = format!(
            "LEAN_PATH={build_str} {lean_q} -R {} -o {} {}",
            shell_quote(&parent.to_string_lossy()),
            shell_quote(&olean.to_string_lossy()),
            shell_quote(&src_full.to_string_lossy())
        );
        let out = executor.run_shell(&cmd, root);
        if out.exit_code != 0 {
            let _ = fs::remove_dir_all(&build_dir);
            let detail = format!(
                "Lean compilation failed on '{src_rel}' (exit={})",
                out.exit_code
            );
            return Ok(Some(BfsOutcome {
                passed: false,
                verdict: ProofVerdict::Violated {
                    invariant: String::from("lean_typecheck"),
                    detail: detail.clone(),
                    witness: format!("{}\n{}", out.stdout, out.stderr),
                },
                states_explored: 0,
                max_depth: 0,
                violated_invariant: Some(String::from("lean_typecheck")),
                trace: None,
                detail,
            }));
        }
    }

    let theorems = if model.theorems.is_empty() {
        extract_lean_theorem_names(all_cleaned)
    } else {
        model.theorems.clone()
    };
    if theorems.is_empty() {
        let _ = fs::remove_dir_all(&build_dir);
        return Ok(Some(unknown_outcome(
            UnknownReason::EmptyProperties,
            "no_lean_theorems",
            format!("Lean model '{}' declares zero theorems", model.name),
        )));
    }
    let root_stem = Path::new(&model.spec)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main");
    let mut ax_src = format!("import {root_stem}\n");
    for thm in &theorems {
        let _ = writeln!(ax_src, "#print axioms {thm}");
    }
    let ax_file = build_dir.join("_AxiomCheck.lean");
    fs::write(&ax_file, ax_src).map_err(FormalError::from)?;
    let ax_cmd = format!(
        "LEAN_PATH={build_str} {lean_q} {}",
        shell_quote(&ax_file.to_string_lossy())
    );
    let ax_out = executor.run_shell(&ax_cmd, root);
    if ax_out.exit_code != 0 {
        let _ = fs::remove_dir_all(&build_dir);
        let detail = format!("Lean #print axioms failed (exit={})", ax_out.exit_code);
        return Ok(Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("lean_axiom_check"),
                detail: detail.clone(),
                witness: ax_out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("lean_axiom_check")),
            trace: None,
            detail,
        }));
    }
    let allowed_set: BTreeSet<String> = effective_allowed.iter().cloned().collect();
    let combined_ax = format!("{}\n{}", ax_out.stdout, ax_out.stderr);
    if let Err((reason, msg)) = parse_lean_axiom_output(&combined_ax, &theorems, &allowed_set) {
        let _ = fs::remove_dir_all(&build_dir);
        return Ok(Some(unknown_outcome(reason, "lean_axioms", msg)));
    }

    let diff_fail =
        run_lean_differential_bridge(root, model, &lean_bin, &build_dir, seed, executor);
    let _ = fs::remove_dir_all(&build_dir);
    Ok(diff_fail)
}

fn run_lean_differential_bridge(
    root: &Path,
    model: &ModelEntry,
    lean_bin: &str,
    build_dir: &Path,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Option<BfsOutcome> {
    let base_cmd = if !model.differential_cmd.trim().is_empty() {
        model.differential_cmd.clone()
    } else if !model.differential_pkg.is_empty() && !model.differential_test.is_empty() {
        format!(
            "cargo nextest run --locked --no-tests=fail -p {} --test {}",
            shell_quote(&model.differential_pkg),
            shell_quote(&model.differential_test)
        )
    } else {
        return None;
    };
    let lb = shell_quote(lean_bin);
    let lp = shell_quote(&build_dir.to_string_lossy());
    let sd = shell_quote(seed);
    let full_cmd = format!(
        "export RATCHET_LEAN_BIN={lb} MORPHEUS_LEAN_BIN={lb} RATCHET_LEAN_PATH={lp} MORPHEUS_LEAN_PATH={lp} RATCHET_LEAN_REQUIRE=1 MORPHEUS_LEAN_REQUIRE=1 RATCHET_FORMAL_SEED={sd} MORPHEUS_FORMAL_SEED={sd} CARGO_INCREMENTAL=0; {base_cmd}"
    );
    let out = executor.run_shell(&full_cmd, root);
    if out.exit_code != 0 {
        let detail = format!("differential check failed (exit={})", out.exit_code);
        return Some(BfsOutcome {
            passed: false,
            verdict: ProofVerdict::Violated {
                invariant: String::from("differential_check"),
                detail: detail.clone(),
                witness: out.stderr,
            },
            states_explored: 0,
            max_depth: 0,
            violated_invariant: Some(String::from("differential_check")),
            trace: None,
            detail,
        });
    }
    None
}

pub(super) fn evaluate_aeneas_model(
    root: &Path,
    meta: &FormalMeta,
    model: &ModelEntry,
    spec_text: &str,
    prover_override: &str,
    seed: &str,
    executor: &dyn CommandExecutor,
) -> Result<BfsOutcome, FormalError> {
    if model.aeneas_source.is_none() {
        return Ok(unknown_outcome(
            UnknownReason::UnverifiedModel,
            "missing_aeneas_source",
            format!("Aeneas model '{}' missing 'aeneas_source'", model.name),
        ));
    }
    if !model.theorems.is_empty() || model.sources.iter().any(|s| is_lean_extension(s)) {
        return evaluate_lean_model(
            root,
            meta,
            model,
            spec_text,
            prover_override,
            seed,
            executor,
        );
    }
    if let Some(fail) = verify_aeneas_zero_diff(root, meta, model, prover_override, executor)? {
        return Ok(fail);
    }
    let detail = format!(
        "Charon/Aeneas extraction matched committed '{}'",
        model.aeneas_output.as_deref().unwrap_or(&model.spec)
    );
    Ok(BfsOutcome {
        passed: true,
        verdict: ProofVerdict::Proved {
            states: 1,
            depth: 1,
            detail: detail.clone(),
        },
        states_explored: 1,
        max_depth: 1,
        violated_invariant: None,
        trace: None,
        detail,
    })
}
