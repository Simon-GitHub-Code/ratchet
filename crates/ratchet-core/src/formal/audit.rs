#[allow(clippy::wildcard_imports)]
use super::*;
use crate::json::JsonValue;
use crate::runner::CommandExecutor;
use crate::toml::{TomlValue, parse_toml};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditOptions {
    pub manifest: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditFinding {
    pub check: String,
    pub reason: UnknownReason,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalAuditReport {
    pub passed: bool,
    pub verdict: ProofVerdict,
    pub models_checked: usize,
    pub findings: Vec<AuditFinding>,
}

impl FormalAuditReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let rows = self
            .findings
            .iter()
            .map(|f| {
                JsonValue::Object(vec![
                    (String::from("check"), JsonValue::Str(f.check.clone())),
                    (
                        String::from("reason"),
                        JsonValue::Str(String::from(f.reason.as_str())),
                    ),
                    (String::from("message"), JsonValue::Str(f.message.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("verdict"), self.verdict.to_json_value()),
            (
                String::from("models_checked"),
                JsonValue::U64(self.models_checked as u64),
            ),
            (String::from("findings"), JsonValue::Array(rows)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        if self.passed {
            return format!(
                "ratchet formal audit: pass (verdict={}, models={})\n",
                self.verdict.status_str(),
                self.models_checked
            );
        }
        let mut out = String::new();
        let _ = writeln!(
            out,
            "ratchet formal audit: fail (verdict={}, findings={})",
            self.verdict.status_str(),
            self.findings.len()
        );
        for f in &self.findings {
            let _ = writeln!(out, "  [{}] ({}) {}", f.check, f.reason.as_str(), f.message);
        }
        out
    }
}

fn push_audit(
    findings: &mut Vec<AuditFinding>,
    check: &str,
    reason: UnknownReason,
    message: String,
) {
    findings.push(AuditFinding {
        check: check.to_owned(),
        reason,
        message,
    });
}

pub(super) fn parse_backticked_items(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('`') else {
            break;
        };
        let token = after_start[..end].trim();
        if !token.is_empty() {
            out.push(token.to_owned());
        }
        rest = &after_start[end + 1..];
    }
    out
}

#[cfg(test)]
pub(super) fn parse_binding_formal_meta(
    root: &Path,
    findings: &mut Vec<AuditFinding>,
) -> (BTreeSet<String>, Option<String>) {
    parse_binding_formal_meta_opts(root, true, findings)
}

pub(super) fn parse_binding_formal_meta_opts(
    root: &Path,
    require_synced: bool,
    findings: &mut Vec<AuditFinding>,
) -> (BTreeSet<String>, Option<String>) {
    let binding_path = root.join("docs/process/binding.md");
    let Ok(text) = fs::read_to_string(&binding_path) else {
        if let Ok(cfg) = crate::RatchetConfig::load(&root.join(crate::CONFIG_FILENAME))
            && !cfg.formal.is_empty()
        {
            let mut mirrors = BTreeSet::new();
            let mut synced: Option<String> = None;
            for entry in &cfg.formal {
                let src: &[String] = if entry.mirrors.is_empty() {
                    std::slice::from_ref(&entry.spec)
                } else {
                    &entry.mirrors
                };
                mirrors.extend(
                    src.iter()
                        .map(|m| m.trim())
                        .filter(|m| !m.is_empty())
                        .map(str::to_owned),
                );
                if synced.is_none() {
                    synced.clone_from(&entry.synced);
                }
            }
            return (mirrors, synced);
        }
        push_audit(
            findings,
            "binding",
            UnknownReason::DriftedMirrors,
            String::from("missing docs/process/binding.md"),
        );
        return (BTreeSet::new(), None);
    };
    let mut mirrors_line: Option<&str> = None;
    let mut synced_line: Option<&str> = None;
    let mut in_formal_section = false;
    let mut fence_marker: Option<char> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(ch) = fence_marker {
            if trimmed.starts_with(if ch == '`' { "```" } else { "~~~" }) {
                fence_marker = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence_marker = Some('`');
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence_marker = Some('~');
            continue;
        }
        if let Some(h2) = trimmed.strip_prefix("## ") {
            in_formal_section = h2.trim().eq_ignore_ascii_case("Formal verification");
            continue;
        }
        if trimmed.starts_with("# ") {
            in_formal_section = false;
            continue;
        }
        if !in_formal_section {
            continue;
        }
        if mirrors_line.is_none()
            && let Some(rest) = trimmed.strip_prefix("- Mirrors:")
        {
            mirrors_line = Some(rest.trim());
        } else if synced_line.is_none()
            && let Some(rest) = trimmed.strip_prefix("- Synced:")
        {
            synced_line = Some(rest.trim());
        }
    }
    let mut mirrors = BTreeSet::new();
    if let Some(raw) = mirrors_line {
        if raw.contains('<') {
            push_audit(
                findings,
                "binding-mirrors",
                UnknownReason::DriftedMirrors,
                String::from("docs/process/binding.md '- Mirrors:' still has template placeholder"),
            );
        } else {
            for item in parse_backticked_items(raw) {
                mirrors.insert(normalize_rel(&item));
            }
        }
    } else {
        push_audit(
            findings,
            "binding-mirrors",
            UnknownReason::DriftedMirrors,
            String::from("docs/process/binding.md missing '- Mirrors:' under Formal verification"),
        );
    }
    let synced = if require_synced {
        parse_synced_sha(synced_line, findings)
    } else {
        None
    };
    (mirrors, synced)
}

fn parse_synced_sha(synced_line: Option<&str>, findings: &mut Vec<AuditFinding>) -> Option<String> {
    let Some(raw) = synced_line else {
        push_audit(
            findings,
            "binding-synced",
            UnknownReason::DriftedMirrors,
            String::from("docs/process/binding.md missing '- Synced:' commit SHA"),
        );
        return None;
    };
    let candidate = parse_backticked_items(raw)
        .into_iter()
        .next()
        .unwrap_or_else(|| raw.split_whitespace().next().unwrap_or("").to_owned());
    let valid_sha = candidate.len() >= 7 && candidate.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid_sha {
        push_audit(
            findings,
            "binding-synced",
            UnknownReason::DriftedMirrors,
            format!("docs/process/binding.md '- Synced:' has invalid commit SHA '{raw}'"),
        );
        return None;
    }
    Some(candidate)
}

fn audit_synced_git_ancestry(
    root: &Path,
    synced_sha: &str,
    mirrors: &BTreeSet<String>,
    executor: &dyn CommandExecutor,
    findings: &mut Vec<AuditFinding>,
) {
    let anc = executor.run_program(
        "git",
        &["merge-base", "--is-ancestor", synced_sha, "HEAD"],
        root,
    );
    if anc.exit_code != 0 {
        push_audit(
            findings,
            "synced-ancestry",
            UnknownReason::DriftedMirrors,
            format!("docs/process/binding.md '- Synced: {synced_sha}' is not an ancestor of HEAD"),
        );
        return;
    }
    if mirrors.is_empty() {
        return;
    }
    let range = format!("{synced_sha}..HEAD");
    let mut args: Vec<&str> = vec!["log", "--format=%H", &range, "--"];
    let mirror_list: Vec<&str> = mirrors.iter().map(String::as_str).collect();
    args.extend_from_slice(&mirror_list);
    let log_out = executor.run_program("git", &args, root);
    if log_out.exit_code != 0 {
        push_audit(
            findings,
            "synced-ancestry",
            UnknownReason::DriftedMirrors,
            format!("failed to check git log {range} for formal mirrors"),
        );
        return;
    }
    let commits: Vec<&str> = log_out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if commits.is_empty() {
        return;
    }
    push_audit(
        findings,
        "synced-drift",
        UnknownReason::DriftedMirrors,
        format!(
            "'- Mirrors:' drifted by {} commit(s) since '- Synced: {synced_sha}' (latest {}); update formal models and advance '- Synced:'",
            commits.len(),
            commits[0]
        ),
    );
}

pub(super) fn normalize_rel(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced
        .strip_prefix("./")
        .unwrap_or(&replaced)
        .trim()
        .to_owned()
}

pub(super) fn load_quality_formal_bites(
    root: &Path,
    findings: &mut Vec<AuditFinding>,
) -> (bool, BTreeSet<String>) {
    let mut files = Vec::new();
    let main_bites = root.join("quality/bites.toml");
    if main_bites.is_file() {
        files.push(main_bites);
    }
    let bites_dir = root.join("quality/bites.d");
    if let Ok(entries) = fs::read_dir(&bites_dir) {
        let mut sub: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        sub.sort();
        files.extend(sub);
    }
    if files.is_empty() {
        return (false, BTreeSet::new());
    }
    let mut names = BTreeSet::new();
    for path in &files {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(parsed) = parse_toml(&text) else {
            push_audit(
                findings,
                "code-bites",
                UnknownReason::UnverifiedModel,
                format!("{}: invalid TOML", path.display()),
            );
            continue;
        };
        for key in ["bite", "bites"] {
            let Some(arr) = parsed.get(key).and_then(TomlValue::as_array) else {
                continue;
            };
            for item in arr {
                let Some(tbl) = item.as_table() else {
                    continue;
                };
                let gate = toml_opt_str(tbl, "gate", "formal");
                let name = toml_opt_str(tbl, "name", "");
                if !name.is_empty() && gate.starts_with("formal") {
                    names.insert(name);
                }
            }
        }
    }
    (true, names)
}

fn extract_tla_next_actions(spec_text: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = spec_text.lines().collect();
    let mut in_next = false;
    let mut body = String::new();
    for line in lines {
        let trimmed = line.trim();
        if !in_next {
            if let Some(rest) = trimmed.strip_prefix("Next")
                && let Some(after_eq) = rest.trim_start().strip_prefix("==")
            {
                in_next = true;
                body.push_str(after_eq);
                body.push('\n');
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("====") {
            break;
        }
        if let Some((lhs, _)) = trimmed.split_once("==")
            && lhs
                .trim()
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            && !trimmed.starts_with("\\/")
        {
            break;
        }
        body.push_str(trimmed);
        body.push('\n');
    }
    let mut actions = BTreeSet::new();
    for part in body.split("\\/") {
        if let Some(tok) = part
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .find(|w| !w.is_empty())
        {
            actions.insert(tok.to_owned());
        }
    }
    actions
}

fn tla_defines_predicate(spec_text: &str, pred: &str) -> bool {
    spec_text.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed
            .strip_prefix(pred)
            .is_some_and(|rest| rest.trim_start().starts_with("=="))
    })
}

pub(super) fn is_concrete_violation_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("fail")
        && !trimmed.eq_ignore_ascii_case("error")
        && !trimmed.eq_ignore_ascii_case("true")
        && !trimmed.eq_ignore_ascii_case("false")
}

pub(super) fn matching_bites_for_model<'a>(
    model: &ModelEntry,
    bites: &'a [ModelBite],
) -> Vec<&'a ModelBite> {
    let norm_spec = normalize_rel(&model.spec);
    bites
        .iter()
        .filter(|b| {
            (!b.model.is_empty() && b.model == model.name)
                || (!b.spec.is_empty() && normalize_rel(&b.spec) == norm_spec)
        })
        .collect()
}

fn audit_tla_or_sm_model(
    root: &Path,
    model: &ModelEntry,
    model_bites: &[ModelBite],
    findings: &mut Vec<AuditFinding>,
) {
    let spec_path = root.join(&model.spec);
    let Ok(spec_text) = fs::read_to_string(&spec_path) else {
        push_audit(
            findings,
            "tla-model",
            UnknownReason::UnverifiedModel,
            format!("formal/manifest.toml: missing spec '{}'", model.spec),
        );
        return;
    };
    if !model.config.is_empty() && !root.join(&model.config).is_file() {
        push_audit(
            findings,
            "tla-model",
            UnknownReason::UnverifiedModel,
            format!("formal/manifest.toml: missing config '{}'", model.config),
        );
    }
    if !model.mode.is_empty() && !matches!(model.mode.as_str(), "seeded" | "exhaustive") {
        push_audit(
            findings,
            "tla-model",
            UnknownReason::UnverifiedModel,
            format!("model '{}' has invalid mode '{}'", model.name, model.mode),
        );
    }
    if model.min_states == 0 {
        push_audit(
            findings,
            "tla-floors",
            UnknownReason::IncompleteSpace,
            format!("model '{}' must set min_states >= 1", model.name),
        );
    }
    if is_tla_extension(&model.spec) && !model.config.is_empty() {
        audit_full_tla_contract(model, &spec_text, findings);
    }
    let matching = matching_bites_for_model(model, model_bites);
    if matching.is_empty() {
        push_audit(
            findings,
            "model-bites",
            UnknownReason::EmptyProperties,
            format!(
                "formal/model-bites.toml: model '{}' has no fail-first mechanism witness",
                model.name
            ),
        );
    }
    for mb in matching {
        if mb.find.is_empty() || !spec_text.contains(&mb.find) || mb.find == mb.replace {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::UnverifiedModel,
                format!(
                    "formal/model-bites.toml: bite '{}' find anchor missing in '{}'",
                    mb.name, model.spec
                ),
            );
        }
        if !is_concrete_violation_name(&mb.expect_violation) {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::EmptyProperties,
                format!(
                    "formal/model-bites.toml: bite '{}' must set a concrete expect_violation",
                    mb.name
                ),
            );
        }
    }
}

fn audit_full_tla_contract(model: &ModelEntry, spec_text: &str, findings: &mut Vec<AuditFinding>) {
    let next_actions = extract_tla_next_actions(spec_text);
    for act in model
        .required_actions
        .iter()
        .chain(model.negative_actions.iter())
    {
        if !next_actions.contains(act) {
            push_audit(
                findings,
                "tla-actions",
                UnknownReason::IncompleteSpace,
                format!("model '{}' action '{act}' is not in Next ==", model.name),
            );
        }
    }
    for pred in &model.hazard_reachability {
        if !tla_defines_predicate(spec_text, pred) {
            push_audit(
                findings,
                "tla-hazards",
                UnknownReason::IncompleteSpace,
                format!(
                    "model '{}' hazard predicate '{pred}' is not defined in '{}'",
                    model.name, model.spec
                ),
            );
        }
    }
    let has_driver = !model.driver_cmd.is_empty() || !model.driver_pkg.is_empty();
    if has_driver {
        let valid_neg = model
            .negative_mutation
            .as_ref()
            .is_some_and(|m| !m.find.is_empty() && !m.replace.is_empty());
        if !valid_neg {
            push_audit(
                findings,
                "tla-negative-mutation",
                UnknownReason::EmptyProperties,
                format!(
                    "model '{}' with trace driver must declare negative_mutation.find and .replace",
                    model.name
                ),
            );
        }
    }
}

fn lean_declares_theorem(cleaned_text: &str, full_or_short: &str) -> bool {
    let short = full_or_short.rsplit('.').next().unwrap_or(full_or_short);
    for line in cleaned_text.lines() {
        let words = split_ident_words(line);
        for (idx, w) in words.iter().enumerate() {
            if matches!(*w, "theorem" | "lemma")
                && let Some(name) = words.get(idx + 1)
                && (*name == full_or_short || *name == short)
            {
                return true;
            }
        }
    }
    false
}

fn audit_lean_model(
    root: &Path,
    model: &ModelEntry,
    model_bites: &[ModelBite],
    findings: &mut Vec<AuditFinding>,
) {
    let sources: Vec<String> = if model.sources.is_empty() {
        vec![model.spec.clone()]
    } else {
        model.sources.clone()
    };
    let mut combined_cleaned = String::new();
    for src_rel in &sources {
        let path = root.join(src_rel);
        let Ok(raw) = fs::read_to_string(&path) else {
            push_audit(
                findings,
                "lean-source",
                UnknownReason::UnverifiedModel,
                format!("formal/manifest.toml: missing Lean source '{src_rel}'"),
            );
            continue;
        };
        for (reason, msg) in scan_lean_audit_escapes(src_rel, &raw) {
            push_audit(findings, "lean-escape", reason, msg);
        }
        combined_cleaned.push_str(&strip_lean_comments(&raw));
        combined_cleaned.push('\n');
    }
    if model.witness_theorems.is_empty() {
        push_audit(
            findings,
            "lean-witness",
            UnknownReason::EmptyProperties,
            format!(
                "lean model '{}' must declare non-empty witness_theorems",
                model.name
            ),
        );
    }
    for witness in &model.witness_theorems {
        if !witness.contains("witness") {
            push_audit(
                findings,
                "lean-witness",
                UnknownReason::EmptyProperties,
                format!(
                    "lean model '{}' witness_theorem '{witness}' must carry a *_witness name",
                    model.name
                ),
            );
        }
        if !model.theorems.is_empty() && !model.theorems.contains(witness) {
            push_audit(
                findings,
                "lean-witness",
                UnknownReason::EmptyProperties,
                format!(
                    "lean model '{}' witness_theorem '{witness}' must also appear in theorems",
                    model.name
                ),
            );
        }
        if !combined_cleaned.is_empty() && !lean_declares_theorem(&combined_cleaned, witness) {
            push_audit(
                findings,
                "lean-witness",
                UnknownReason::EmptyProperties,
                format!(
                    "lean model '{}' witness_theorem '{witness}' not found in Lean sources",
                    model.name
                ),
            );
        }
    }
    if let Some(aeneas_out) = &model.aeneas_output
        && !sources
            .iter()
            .any(|s| normalize_rel(s) == normalize_rel(aeneas_out))
    {
        push_audit(
            findings,
            "aeneas-output",
            UnknownReason::UnverifiedModel,
            format!(
                "model '{}' aeneas_output '{aeneas_out}' must be listed in sources",
                model.name
            ),
        );
    }
    if model.code_bites.is_empty() && matching_bites_for_model(model, model_bites).is_empty() {
        push_audit(
            findings,
            "model-bites",
            UnknownReason::EmptyProperties,
            format!(
                "formal/model-bites.toml: model '{}' has no fail-first mechanism witness",
                model.name
            ),
        );
    }
}

pub(super) fn strip_rust_comments_and_strings(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut block_depth = 0_usize;
    while i < bytes.len() {
        let ch = bytes[i];
        let nxt = bytes.get(i + 1).copied();
        if block_depth > 0 {
            if ch == b'/' && nxt == Some(b'*') {
                block_depth += 1;
                i += 2;
            } else if ch == b'*' && nxt == Some(b'/') {
                block_depth -= 1;
                i += 2;
            } else {
                out.push(if ch == b'\n' { '\n' } else { ' ' });
                i += 1;
            }
            continue;
        }
        if ch == b'/' && nxt == Some(b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && nxt == Some(b'*') {
            block_depth = 1;
            i += 2;
            continue;
        }
        if ch == b'r'
            && matches!(nxt, Some(b'"' | b'#'))
            && let Some(next_idx) = skip_rust_raw_string(bytes, i, &mut out)
        {
            i = next_idx;
            continue;
        }
        if ch == b'"' {
            out.push_str("\"\"");
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        if ch == b'\''
            && let Some(next_idx) = skip_rust_char_lit(bytes, i, &mut out)
        {
            i = next_idx;
            continue;
        }
        let c = text[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn skip_rust_raw_string(bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    let mut i = start + 1;
    let mut hashes = 0_usize;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    out.push_str("\"\"");
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        if bytes[i] == b'"'
            && bytes
                .get(i + 1..i + 1 + hashes)
                .is_some_and(|s| s.iter().all(|b| *b == b'#'))
        {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(bytes.len())
}

fn skip_rust_char_lit(bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    if bytes.get(start + 1) == Some(&b'\\') {
        let mut i = start + 3;
        while i < bytes.len() && i <= start + 10 {
            if bytes[i] == b'\'' {
                out.push(' ');
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    if bytes.get(start + 2) == Some(&b'\'') {
        out.push(' ');
        return Some(start + 3);
    }
    None
}

pub(super) fn strip_rust_cfg_test_blocks(cleaned: &str) -> String {
    let bytes = cleaned.as_bytes();
    let mut out = String::with_capacity(cleaned.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#'
            && let Some(after_attr) = match_cfg_test_attr(bytes, i)
        {
            i = skip_attributed_item(bytes, after_attr, &mut out);
            continue;
        }
        let c = cleaned[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn match_cfg_test_attr(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    let mut depth = 1_usize;
    i += 1;
    let mut compact = String::new();
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if b == b'[' {
            depth += 1;
        } else if b == b']' {
            depth -= 1;
        }
        if depth > 0 && !b.is_ascii_whitespace() {
            compact.push(b as char);
        }
        i += 1;
    }
    (compact == "cfg(test)").then_some(i)
}

fn skip_attributed_item(bytes: &[u8], mut i: usize, out: &mut String) -> usize {
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
        if bytes.get(i) == Some(&b'#') {
            while i < bytes.len() && bytes[i] != b']' {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            continue;
        }
        break;
    }
    while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b';' {
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        i += 1;
    }
    if bytes.get(i) == Some(&b';') {
        return i + 1;
    }
    if bytes.get(i) == Some(&b'{') {
        let mut depth = 1_usize;
        i += 1;
        while i < bytes.len() && depth > 0 {
            if bytes[i] == b'{' {
                depth += 1;
            } else if bytes[i] == b'}' {
                depth -= 1;
            } else if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
    }
    i
}

pub(super) fn extract_rust_pub_fns(product_code: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in product_code.lines() {
        let words: Vec<&str> = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect();
        for idx in 0..words.len() {
            if words[idx] == "pub" {
                let fn_pos = if words.get(idx + 1) == Some(&"fn") {
                    Some(idx + 2)
                } else if words.get(idx + 1) == Some(&"const") && words.get(idx + 2) == Some(&"fn")
                {
                    Some(idx + 3)
                } else {
                    None
                };
                if let Some(p) = fn_pos
                    && let Some(name) = words.get(p)
                    && !out.iter().any(|existing| existing == name)
                {
                    out.push((*name).to_owned());
                }
            }
        }
    }
    out
}

pub(super) fn contains_rust_fn_call(product_code: &str, fn_name: &str) -> bool {
    let bytes = product_code.as_bytes();
    let needle = fn_name.as_bytes();
    let mut pos = 0;
    while let Some(offset) = product_code[pos..].find(fn_name) {
        let idx = pos + offset;
        let before_ok =
            idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        let after_idx = idx + needle.len();
        let after_ok = after_idx == bytes.len()
            || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
        if before_ok && after_ok {
            let prev_tok = product_code[..idx]
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .rfind(|w| !w.is_empty());
            let mut next_non_ws = after_idx;
            while next_non_ws < bytes.len() && bytes[next_non_ws].is_ascii_whitespace() {
                next_non_ws += 1;
            }
            if prev_tok != Some("fn") && bytes.get(next_non_ws) == Some(&b'(') {
                return true;
            }
        }
        pos = after_idx;
    }
    false
}

pub(super) fn is_rust_test_source_path(rel: &str) -> bool {
    if rel.starts_with("crates/test-support/") || rel.contains("/tests/") {
        return true;
    }
    let file_name = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    file_name == "tests.rs"
        || file_name == "test.rs"
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_tests.rs")
}

fn collect_product_rs_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let crates_dir = root.join("crates");
    if let Ok(entries) = fs::read_dir(&crates_dir) {
        let mut crate_dirs: Vec<PathBuf> =
            entries.filter_map(Result::ok).map(|e| e.path()).collect();
        crate_dirs.sort();
        for cdir in crate_dirs {
            walk_rs_files(root, &cdir.join("src"), &mut out);
        }
    }
    walk_rs_files(root, &root.join("src"), &mut out);
    out.retain(|(rel, _)| !is_rust_test_source_path(rel));
    out
}

pub(super) fn walk_rs_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            walk_rs_files(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push((normalize_rel(&rel.to_string_lossy()), path));
        }
    }
}

fn audit_aeneas_callers(root: &Path, models: &[ModelEntry], findings: &mut Vec<AuditFinding>) {
    let aeneas_sources: Vec<String> = models
        .iter()
        .filter_map(|m| m.aeneas_source.as_ref())
        .map(|s| normalize_rel(s))
        .collect();
    if aeneas_sources.is_empty() {
        return;
    }
    let mut uncalled_by_src: Vec<(String, BTreeSet<String>)> = Vec::new();
    for src_rel in &aeneas_sources {
        let src_path = root.join(src_rel);
        let Ok(raw) = fs::read_to_string(&src_path) else {
            push_audit(
                findings,
                "aeneas-caller",
                UnknownReason::UnverifiedModel,
                format!("missing aeneas_source '{src_rel}'"),
            );
            continue;
        };
        let stripped = strip_rust_cfg_test_blocks(&strip_rust_comments_and_strings(&raw));
        let pub_fns = extract_rust_pub_fns(&stripped);
        if pub_fns.is_empty() {
            push_audit(
                findings,
                "aeneas-caller",
                UnknownReason::MissingCaller,
                format!("{src_rel}: aeneas_source declares zero pub fn kernels"),
            );
            continue;
        }
        uncalled_by_src.push((src_rel.clone(), pub_fns.into_iter().collect()));
    }
    if uncalled_by_src.is_empty() {
        return;
    }
    for (rel, path) in collect_product_rs_files(root) {
        if uncalled_by_src
            .iter()
            .all(|(_, pending)| pending.is_empty())
        {
            break;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let any_mention = uncalled_by_src.iter().any(|(src_rel, pending)| {
            *src_rel != rel && pending.iter().any(|fn_name| raw.contains(fn_name.as_str()))
        });
        if !any_mention {
            continue;
        }
        let product = strip_rust_cfg_test_blocks(&strip_rust_comments_and_strings(&raw));
        for (src_rel, pending) in &mut uncalled_by_src {
            if *src_rel == rel {
                continue;
            }
            pending.retain(|fn_name| !contains_rust_fn_call(&product, fn_name));
        }
    }
    for (src_rel, pending) in uncalled_by_src {
        for fn_name in pending {
            push_audit(
                findings,
                "aeneas-caller",
                UnknownReason::MissingCaller,
                format!(
                    "aeneas-uncalled-kernel: {src_rel}: pub fn '{fn_name}' has zero production callers"
                ),
            );
        }
    }
}

pub(super) fn audit_kani_file(rel: &str, raw_text: &str, findings: &mut Vec<AuditFinding>) {
    let cleaned = strip_rust_comments_and_strings(raw_text);
    let compact_all: String = cleaned
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let mut search_from = 0_usize;
    while let Some(attr_off) = cleaned[search_from..].find("#[kani::proof") {
        let attr_idx = search_from + attr_off;
        let after_header = &cleaned[attr_idx..];
        let contract_target = after_header
            .strip_prefix("#[kani::proof_for_contract(")
            .and_then(|rest| rest.split_once(")]"))
            .map(|(target, _)| target.trim().rsplit("::").next().unwrap_or(target.trim()));
        let Some(fn_off) = after_header.find("fn ") else {
            break;
        };
        let fn_rest = &after_header[fn_off + 3..];
        let fn_name: String = fn_rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let Some(open_off) = fn_rest.find('{') else {
            break;
        };
        let body_start = attr_idx + fn_off + 3 + open_off + 1;
        let bytes = cleaned.as_bytes();
        let mut depth = 1_usize;
        let mut idx = body_start;
        while idx < bytes.len() && depth > 0 {
            if bytes[idx] == b'{' {
                depth += 1;
            } else if bytes[idx] == b'}' {
                depth -= 1;
            }
            idx += 1;
        }
        let body_end = if depth == 0 {
            idx.saturating_sub(1)
        } else {
            cleaned.len()
        };
        let body = &cleaned[body_start..body_end];
        check_kani_harness_body(rel, &fn_name, contract_target, body, &compact_all, findings);
        search_from = idx;
    }
}

fn check_kani_harness_body(
    rel: &str,
    fn_name: &str,
    contract_target: Option<&str>,
    body: &str,
    compact_all: &str,
    findings: &mut Vec<AuditFinding>,
) {
    let body_compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let has_assert = body_compact.contains("assert!(")
        || body_compact.contains("assert_eq!(")
        || body_compact.contains("assert_ne!(")
        || body_compact.contains("kani::assert(");
    if let Some(target_fn) = contract_target {
        let needle = format!("fn{target_fn}(");
        let has_ensures = compact_all.contains("#[kani::ensures(") && compact_all.contains(&needle);
        let has_requires =
            compact_all.contains("#[kani::requires(") && compact_all.contains(&needle);
        let trivial_ensures = compact_all.contains("#[kani::ensures(|_|true)]")
            || compact_all.contains("#[kani::ensures(true)]")
            || compact_all.contains("*res==*res");
        if trivial_ensures || (has_requires && !has_ensures) {
            push_audit(
                findings,
                "kani-one-sided-contract",
                UnknownReason::EmptyProperties,
                format!(
                    "{rel}: #[kani::proof_for_contract({target_fn})] '{fn_name}' uses a one-sided or trivial contract"
                ),
            );
        } else if !has_ensures && !has_assert {
            push_audit(
                findings,
                "kani-postcondition",
                UnknownReason::EmptyProperties,
                format!(
                    "{rel}: #[kani::proof_for_contract({target_fn})] '{fn_name}' lacks #[kani::ensures(...)] postcondition"
                ),
            );
        }
    } else if !has_assert {
        push_audit(
            findings,
            "kani-postcondition",
            UnknownReason::EmptyProperties,
            format!("{rel}: #[kani::proof] '{fn_name}' has no assert! postcondition"),
        );
    }
    if !body_compact.contains("kani::cover!(") {
        push_audit(
            findings,
            "kani-cover",
            UnknownReason::EmptyProperties,
            format!("{rel}: #[kani::proof] '{fn_name}' has no kani::cover! reachability check"),
        );
    }
}

pub(super) fn audit_kani_targets(
    root: &Path,
    models: &[ModelEntry],
    explicit_paths: &[PathBuf],
    findings: &mut Vec<AuditFinding>,
) {
    let mut targets: Vec<(String, PathBuf)> = Vec::new();
    if explicit_paths.is_empty() {
        for m in models.iter().filter(|m| m.backend == FormalBackend::Kani) {
            let mut files = vec![m.spec.clone()];
            files.extend(m.sources.iter().cloned());
            for rel in files {
                let full = root.join(&rel);
                if full.is_file() {
                    targets.push((normalize_rel(&rel), full));
                } else {
                    push_audit(
                        findings,
                        "kani-source",
                        UnknownReason::UnverifiedModel,
                        format!("missing Kani harness file '{rel}'"),
                    );
                }
            }
        }
        walk_rs_files(root, &root.join("symbolic/src"), &mut targets);
    } else {
        for p in explicit_paths {
            let full = if p.is_absolute() {
                p.clone()
            } else {
                root.join(p)
            };
            if full.extension().is_some_and(|e| e == "rs") && full.is_file() {
                let rel = full.strip_prefix(root).map_or_else(
                    |_| p.to_string_lossy().into_owned(),
                    |r| r.to_string_lossy().into_owned(),
                );
                targets.push((normalize_rel(&rel), full));
            }
        }
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0));
    targets.dedup_by(|a, b| a.0 == b.0);
    for (rel, full) in targets {
        if let Ok(raw) = fs::read_to_string(&full) {
            audit_kani_file(&rel, &raw, findings);
        }
    }
}

pub(super) fn audit_fuzz_targets(
    root: &Path,
    explicit_paths: &[PathBuf],
    findings: &mut Vec<AuditFinding>,
) {
    const INV_MARKERS: &[&str] = &[
        "assert!(",
        "assert_eq!(",
        "assert_ne!(",
        "debug_assert!(",
        "prop_assert!(",
        "check_invariant",
        "verify_",
    ];
    let mut targets: Vec<(String, PathBuf)> = Vec::new();
    if explicit_paths.is_empty() {
        walk_rs_files(root, &root.join("fuzz/fuzz_targets"), &mut targets);
    } else {
        for p in explicit_paths {
            let full = if p.is_absolute() {
                p.clone()
            } else {
                root.join(p)
            };
            if full.is_file() {
                let rel = full
                    .strip_prefix(root)
                    .unwrap_or(&full)
                    .to_string_lossy()
                    .into_owned();
                targets.push((normalize_rel(&rel), full));
            }
        }
    }
    for (rel, raw) in targets
        .into_iter()
        .filter_map(|(rel, full)| fs::read_to_string(&full).ok().map(|r| (rel, r)))
    {
        let cleaned = strip_rust_comments_and_strings(&raw);
        if cleaned.contains("fuzz_target!") && !INV_MARKERS.iter().any(|m| cleaned.contains(m)) {
            push_audit(
                findings,
                "fuzz-panic-only",
                UnknownReason::EmptyProperties,
                format!(
                    "{rel}: fuzz_target! checks only for panics with zero invariant assertions"
                ),
            );
        }
    }
}

fn audit_orphan_formal_files(
    root: &Path,
    declared_files: &BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) {
    let formal_dir = root.join("formal");
    let mut found = Vec::new();
    collect_formal_artifacts(root, &formal_dir, &mut found);
    found.sort();
    for rel in found {
        if !declared_files.contains(&rel) {
            push_audit(
                findings,
                "orphan-formal-file",
                UnknownReason::UnverifiedModel,
                format!(
                    "undeclared formal model file '{rel}': register it in formal/manifest.toml"
                ),
            );
        }
    }
}

fn collect_formal_artifacts(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_formal_artifacts(root, &path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| matches!(ext, "tla" | "cfg" | "lean"))
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(normalize_rel(&rel.to_string_lossy()));
        }
    }
}

pub(super) fn collect_declared_files_and_mirrors(
    root: &Path,
    models: &[ModelEntry],
    has_quality_bites: bool,
    quality_bites: &BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut declared_files = BTreeSet::new();
    let mut declared_mirrors = BTreeSet::new();
    for m in models {
        if !m.spec.is_empty() {
            declared_files.insert(normalize_rel(&m.spec));
        }
        if !m.config.is_empty() {
            declared_files.insert(normalize_rel(&m.config));
        }
        if !m.planted_fault_spec.is_empty() {
            declared_files.insert(normalize_rel(&m.planted_fault_spec));
        }
        for s in &m.sources {
            declared_files.insert(normalize_rel(s));
        }
        if let Some(a_out) = &m.aeneas_output {
            declared_files.insert(normalize_rel(a_out));
        }
        for mir in &m.mirrors {
            let norm = normalize_rel(mir);
            if !root.join(&norm).is_file() {
                push_audit(
                    findings,
                    "mirrors",
                    UnknownReason::DriftedMirrors,
                    format!("model '{}' mirror missing on disk: '{norm}'", m.name),
                );
            }
            declared_mirrors.insert(norm);
        }
        if has_quality_bites && m.code_bites.is_empty() {
            push_audit(
                findings,
                "code-bites",
                UnknownReason::EmptyProperties,
                format!("model '{}' must declare non-empty code_bites", m.name),
            );
        }
        for cb in &m.code_bites {
            if !quality_bites.contains(cb) {
                push_audit(
                    findings,
                    "code-bites",
                    UnknownReason::UnverifiedModel,
                    format!(
                        "model '{}' references unknown quality formal bite '{cb}'",
                        m.name
                    ),
                );
            }
        }
    }
    (declared_files, declared_mirrors)
}

pub(super) fn resolve_formal_root(root: &Path) -> PathBuf {
    let abs = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(root)
    };
    fs::canonicalize(&abs).unwrap_or(abs)
}

#[must_use]
pub fn run_formal_audit(
    root: &Path,
    options: &AuditOptions,
    executor: &dyn CommandExecutor,
) -> FormalAuditReport {
    let resolved_root = resolve_formal_root(root);
    let root = resolved_root.as_path();
    let mut findings = Vec::new();
    let only_symbolic = !options.paths.is_empty()
        && options.paths.iter().all(|p| {
            let s = normalize_rel(&p.to_string_lossy());
            s.starts_with("symbolic/") || Path::new(&s).extension().is_some_and(|e| e == "rs")
        });
    if only_symbolic {
        audit_kani_targets(root, &[], &options.paths, &mut findings);
        return build_audit_report(0, findings);
    }

    let manifest_path = options
        .manifest
        .clone()
        .unwrap_or_else(|| root.join(MANIFEST_PATH));
    let manifest = match load_manifest(&manifest_path) {
        Ok(m) => m,
        Err(err) => {
            push_audit(
                &mut findings,
                "manifest",
                UnknownReason::UnverifiedModel,
                format!("{}: {err}", manifest_path.display()),
            );
            return build_audit_report(0, findings);
        }
    };
    let model_bites = load_audit_model_bites(root, &manifest.models, &mut findings);
    let (has_qbites, quality_bites) = load_quality_formal_bites(root, &mut findings);
    let binding_mirror_hashes = fs::read_to_string(root.join("docs/process/binding.md"))
        .map(|t| super::mirror_hash::parse_binding_mirror_hashes(&t))
        .unwrap_or_default();
    let (binding_mirrors, synced_sha) =
        parse_binding_formal_meta_opts(root, binding_mirror_hashes.is_empty(), &mut findings);

    for model in &manifest.models {
        match model.backend {
            FormalBackend::Tla
            | FormalBackend::Quint
            | FormalBackend::Bounded
            | FormalBackend::Stateful => {
                audit_tla_or_sm_model(root, model, &model_bites, &mut findings);
            }
            FormalBackend::Lean | FormalBackend::Aeneas => {
                if !model.sources.is_empty() || is_lean_extension(&model.spec) {
                    audit_lean_model(root, model, &model_bites, &mut findings);
                }
            }
            FormalBackend::Kani | FormalBackend::Dst => {}
        }
    }
    audit_aeneas_callers(root, &manifest.models, &mut findings);
    let (declared_files, declared_mirrors) = collect_declared_files_and_mirrors(
        root,
        &manifest.models,
        has_qbites,
        &quality_bites,
        &mut findings,
    );
    audit_orphan_formal_files(root, &declared_files, &mut findings);
    audit_mirror_parity(&declared_mirrors, &binding_mirrors, &mut findings);
    if !binding_mirror_hashes.is_empty() {
        super::mirror_hash::audit_mirror_ast_hashes(root, &binding_mirror_hashes, &mut findings);
    } else if let Some(sha) = &synced_sha {
        audit_synced_git_ancestry(root, sha, &binding_mirrors, executor, &mut findings);
    }
    audit_kani_targets(root, &manifest.models, &options.paths, &mut findings);
    audit_fuzz_targets(root, &options.paths, &mut findings);
    build_audit_report(manifest.models.len(), findings)
}

fn load_audit_model_bites(
    root: &Path,
    models: &[ModelEntry],
    findings: &mut Vec<AuditFinding>,
) -> Vec<ModelBite> {
    let needs_bites = models.iter().any(|m| {
        matches!(
            m.backend,
            FormalBackend::Tla
                | FormalBackend::Quint
                | FormalBackend::Bounded
                | FormalBackend::Stateful
                | FormalBackend::Lean
                | FormalBackend::Aeneas
        )
    });
    let bites_path = root.join(MODEL_BITES_PATH);
    if !bites_path.is_file() {
        if needs_bites {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::EmptyProperties,
                format!("missing required {MODEL_BITES_PATH}"),
            );
        }
        return Vec::new();
    }
    match fs::read_to_string(&bites_path)
        .map_err(FormalError::from)
        .and_then(|t| parse_model_bites(&t))
    {
        Ok(b) => b,
        Err(err) => {
            push_audit(
                findings,
                "model-bites",
                UnknownReason::UnverifiedModel,
                format!("{MODEL_BITES_PATH}: {err}"),
            );
            Vec::new()
        }
    }
}

fn audit_mirror_parity(
    declared_mirrors: &BTreeSet<String>,
    binding_mirrors: &BTreeSet<String>,
    findings: &mut Vec<AuditFinding>,
) {
    let missing_in_binding: Vec<&String> = declared_mirrors.difference(binding_mirrors).collect();
    if !missing_in_binding.is_empty() {
        push_audit(
            findings,
            "mirror-parity",
            UnknownReason::DriftedMirrors,
            format!(
                "docs/process/binding.md '- Mirrors:' missing paths declared in formal/manifest.toml: {missing_in_binding:?}"
            ),
        );
    }
    let extra_in_binding: Vec<&String> = binding_mirrors.difference(declared_mirrors).collect();
    if !extra_in_binding.is_empty() {
        push_audit(
            findings,
            "mirror-parity",
            UnknownReason::DriftedMirrors,
            format!(
                "formal/manifest.toml mirrors missing paths listed in docs/process/binding.md: {extra_in_binding:?}"
            ),
        );
    }
}

fn build_audit_report(models_checked: usize, findings: Vec<AuditFinding>) -> FormalAuditReport {
    if let Some(first) = findings.first() {
        let verdict = ProofVerdict::Unknown {
            reason: first.reason,
            detail: first.message.clone(),
        };
        FormalAuditReport {
            passed: false,
            verdict,
            models_checked,
            findings,
        }
    } else {
        let detail = format!("audited {models_checked} formal model(s) with zero static gaps");
        FormalAuditReport {
            passed: true,
            verdict: ProofVerdict::Proved {
                states: models_checked as u64,
                depth: 1,
                detail,
            },
            models_checked,
            findings,
        }
    }
}
