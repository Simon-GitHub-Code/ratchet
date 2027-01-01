use crate::config::glob_matches;
use crate::json::JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use super::{
    BindingGateRow, IGNORED_WALK_DIRS, OwedTrigger, Regex, TriggerKind, TriggerMatch,
    eval_trigger_expr, extract_markdown_section, first_matched_term, format_listing, is_iso_date,
    is_word_char, parse_binding_gate_rows, parse_trigger_expr,
};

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

pub(super) fn walk_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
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

pub(super) fn is_deployment_file(rel: &str, pre_launch_draft: bool) -> bool {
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

pub(super) fn read_project_lifecycle(root: &Path) -> String {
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

pub(super) fn check_declined_deployed_reevaluation(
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

pub(super) fn extract_binding_test_globs(binding_text: &str) -> Vec<String> {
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

pub(super) fn apply_outbound_call_trigger(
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

pub(super) fn apply_ui_e2e_trigger(
    root: &Path,
    tracked: &[String],
    matches: &mut Vec<TriggerMatch>,
) {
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
