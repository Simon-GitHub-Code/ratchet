use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::common::{
    BINDING_PATH, GateOutcome, MANIFEST_PATH, THRESHOLDS_PATH, base_commit, changed_paths,
    commit_subjects, default_branches, extract_backticks, git_raw, git_show, git_trimmed,
    markdown_bullets, markdown_section, markdown_tables, matches_any, read_text_file, split_nul,
};
use crate::CONFIG_FILENAME;
use crate::toml::{TomlValue, parse_toml};

#[derive(Default)]
pub struct GuardDiffOptions {
    pub base: Option<String>,
    pub annotate: bool,
    pub fail_if_present: bool,
    pub fail_unless_additive: bool,
    pub summary: Option<PathBuf>,
}

struct GuardEntry {
    name: String,
    paths: Vec<String>,
    exclude: Vec<String>,
    additive: bool,
}

fn parse_guard_sections(text: &str, sections: &[&str]) -> Vec<GuardEntry> {
    let Ok(parsed) = parse_toml(text) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for &section in sections {
        let Some(items) = parsed.get(section).and_then(TomlValue::as_array) else {
            continue;
        };
        entries.extend(
            items
                .iter()
                .filter_map(TomlValue::as_table)
                .filter_map(|tbl| {
                    let name = tbl.get("name").and_then(TomlValue::as_str)?;
                    let paths = tbl.get("paths").and_then(TomlValue::as_string_list)?;
                    let exclude = tbl
                        .get("exclude")
                        .and_then(TomlValue::as_string_list)
                        .unwrap_or_default();
                    let additive = tbl.get("edit").and_then(TomlValue::as_str) == Some("append")
                        || tbl.get("mode").and_then(TomlValue::as_str) == Some("additive");
                    (!paths.is_empty()).then(|| GuardEntry {
                        name: name.to_owned(),
                        paths,
                        exclude,
                        additive,
                    })
                }),
        );
    }
    entries
}

fn parse_adr_filename(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".md")?;
    let (digits, slug) = stem.split_once('-')?;
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if slug.is_empty()
        || slug.starts_with('-')
        || slug.ends_with('-')
        || slug.contains("--")
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn highest_adr_number_at_base(root: &Path, merge_base: &str) -> u32 {
    let raw = git_raw(
        root,
        &[
            "ls-tree",
            "--full-tree",
            "-z",
            "--name-only",
            merge_base,
            "docs/adr/",
        ],
    )
    .unwrap_or_default();
    split_nul(&raw)
        .into_iter()
        .filter_map(|p| {
            let fname = p.rsplit('/').next()?;
            let lead: String = fname.chars().take_while(char::is_ascii_digit).collect();
            lead.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0)
}

fn additive_record_note(root: &Path, merge_base: &str, path: &str) -> String {
    let Some(after) = read_text_file(&root.join(path)) else {
        return String::from("not additive: it is deleted");
    };
    let before = git_show(root, merge_base, path);
    if let Some(name) = path.strip_prefix("docs/adr/")
        && !name.contains('/')
    {
        if before.is_some() {
            return String::from(
                "not additive: it changes a decision record the default branch already holds",
            );
        }
        let Some(number) = parse_adr_filename(name) else {
            return format!("not additive: {name} is not named NNNN-<slug>.md");
        };
        let highest = highest_adr_number_at_base(root, merge_base);
        if number <= highest {
            return format!(
                "not additive: its number {number:04} is not above {highest:04}, the highest at the merge base"
            );
        }
        let lower = after.to_ascii_lowercase();
        if lower.contains("relaxes:") {
            return String::from(
                "not additive: it carries a Relaxes: line, and relaxing a ratchet is the owner's",
            );
        }
        if lower.contains("supersed") || lower.contains("superced") {
            return String::from(
                "not additive: it speaks of superseding, and superseding a decision record is the owner's",
            );
        }
        let Some(title) = after
            .lines()
            .find_map(|l| l.strip_prefix("# ").map(str::trim))
            .filter(|t| !t.is_empty())
        else {
            return String::from("not additive: it has no '# ' title");
        };
        return format!("additions: ADR {number:04} {title}");
    }
    if path == "GLOSSARY.md" {
        let Some(old) = before else {
            return String::from(
                "not additive: it creates a glossary, and a new vocabulary is the owner's",
            );
        };
        let old_lines: Vec<&str> = old.lines().filter(|l| !l.trim().is_empty()).collect();
        let new_lines: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut kept = 0;
        for line in &new_lines {
            if kept < old_lines.len() && *line == old_lines[kept] {
                kept += 1;
            }
        }
        if kept < old_lines.len() {
            return String::from("not additive: it changes or drops existing glossary lines");
        }
        return String::from("additions: glossary");
    }
    if path.starts_with("tests/ground-truth/") {
        if before.is_some() {
            return String::from(
                "not additive: ground-truth fixtures are immutable once committed",
            );
        }
        return format!("additions: ground-truth fixture {path}");
    }
    if path.starts_with("tests/contracts/")
        || path.starts_with("tests/regressions/")
        || path.starts_with("tests/acceptance/")
    {
        let Some(old) = before else {
            return format!("additions: contract test {path}");
        };
        let old_lines: Vec<&str> = old.lines().filter(|l| !l.trim().is_empty()).collect();
        let new_lines: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut kept = 0;
        for line in &new_lines {
            if kept < old_lines.len() && *line == old_lines[kept] {
                kept += 1;
            }
        }
        if kept < old_lines.len() {
            return String::from("not additive: modifies or removes existing contract test lines");
        }
        let added = new_lines.len().saturating_sub(old_lines.len());
        return if added == 0 {
            String::from("additions: none")
        } else {
            format!("additions: {added} line(s) added to {path}")
        };
    }
    let file_name = path.rsplit('/').next().unwrap_or(path);
    format!(
        "not additive: {file_name} is neither a GLOSSARY.md nor a record under docs/adr/ nor a test contract"
    )
}

fn resolve_default_base_ref(root: &Path, explicit: Option<&str>) -> String {
    if let Some(b) = explicit {
        return b.to_owned();
    }
    let candidates = default_branches(root);
    for cand in &candidates {
        let spec = format!("{cand}^{{commit}}");
        if git_trimmed(root, &["rev-parse", "--verify", "--quiet", &spec]).is_some() {
            return cand.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or(String::from("main"))
}

fn escape_annotation(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn render_guard_summary_md(matches: &[(String, String)], base_ref: &str) -> String {
    if matches.is_empty() {
        return format!(
            "## Guard paths\n\nNo guard path changed against the merge base with `{base_ref}`.\n"
        );
    }
    let mut out = format!(
        "## :warning: {} guard path(s) changed\n\nAgainst the merge base with `{base_ref}`.\n\n| Path | Group |\n| --- | --- |\n",
        matches.len()
    );
    for (path, group) in matches {
        let escaped = path.replace('`', "'").replace('|', "\\|");
        let _ = writeln!(out, "| `{escaped}` | {group} |");
    }
    out
}

#[must_use]
pub fn run_guard_diff(root: &Path, options: &GuardDiffOptions) -> GateOutcome {
    let base_ref = resolve_default_base_ref(root, options.base.as_deref());
    let Some(merge_base) = git_trimmed(root, &["merge-base", &base_ref, "HEAD"])
        .filter(|s| !s.is_empty())
        .or_else(|| base_commit(root, options.base.as_deref()))
    else {
        return GateOutcome {
            gate: String::from("guard-diff"),
            passed: true,
            lines: Vec::new(),
            summary: Some(format!(
                "no guard path changed against the merge base with {base_ref}"
            )),
        };
    };

    let mut entries = Vec::new();
    if let Some(text) = git_show(root, &merge_base, MANIFEST_PATH) {
        entries.extend(parse_guard_sections(&text, &["group", "door"]));
    }
    if let Some(text) = read_text_file(&root.join(MANIFEST_PATH)) {
        entries.extend(parse_guard_sections(&text, &["group", "door"]));
    }
    if let Some(text) = git_show(root, &merge_base, CONFIG_FILENAME) {
        entries.extend(parse_guard_sections(&text, &["guard"]));
    }
    if let Some(text) = read_text_file(&root.join(CONFIG_FILENAME)) {
        entries.extend(parse_guard_sections(&text, &["guard"]));
    }

    let changed = changed_paths(root, &merge_base);
    let mut matches: Vec<(String, String, bool)> = Vec::new();
    for path in changed {
        if let Some(entry) = entries.iter().find(|e| {
            matches_any(&path, &e.paths)
                && (e.exclude.is_empty() || !matches_any(&path, &e.exclude))
        }) {
            matches.push((path, entry.name.clone(), entry.additive));
        }
    }

    let mut notes: BTreeMap<String, String> = BTreeMap::new();
    for (path, _, is_additive) in &matches {
        if *is_additive {
            notes.insert(path.clone(), additive_record_note(root, &merge_base, path));
        }
    }

    let plain_matches: Vec<(String, String)> = matches
        .iter()
        .map(|(p, g, _)| (p.clone(), g.clone()))
        .collect();

    if let Some(summary_path) = &options.summary {
        let md = render_guard_summary_md(&plain_matches, &base_ref);
        let _ = summary_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(fs::create_dir_all);
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(summary_path)
            .and_then(|mut file| file.write_all(md.as_bytes()));
    }

    let mut lines = Vec::new();
    for (path, group, _) in &matches {
        lines.push(format!("{group}\t{path}"));
        if let Some(note) = notes.get(path) {
            lines.push(format!("  {note}"));
        }
    }
    if options.annotate {
        for (path, group, _) in &matches {
            lines.push(format!(
                "::error title=Guard path changed ({group})::{}",
                escape_annotation(path)
            ));
        }
    }
    let summary = if matches.is_empty() {
        Some(format!(
            "no guard path changed against the merge base with {base_ref}"
        ))
    } else {
        None
    };
    let non_additive_present = matches
        .iter()
        .any(|(path, _, _)| !notes.get(path).is_some_and(|n| n.starts_with("additions:")));
    let passed = !((options.fail_if_present && !matches.is_empty())
        || (options.fail_unless_additive && non_additive_present));
    GateOutcome {
        gate: String::from("guard-diff"),
        passed,
        lines,
        summary,
    }
}

const RECORD_GLOBS: [&str; 6] = [
    "**/*.md",
    "**/*.markdown",
    "docs/features/**/verdict.json",
    "quality/owed.toml",
    "quality/snapshots/**",
    ".mise/locks/**",
];

const ADOPTION_PREFIX: &str = "chore(method): adopt";
const HALSTEAD_BUGS_DIVISOR: f64 = 3000.0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeSizeOptions {
    pub base: Option<String>,
    pub enforce_pre_deployed: bool,
    pub strict: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SetCeilingsOptions {
    pub decision_points: Option<usize>,
    pub cognitive_delta: Option<usize>,
    pub halstead_bugs_delta: Option<f64>,
    pub architecture_parts: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChangeSizeReport {
    pub decision_points_added: usize,
    pub decision_points_removed: usize,
    pub cognitive_added: usize,
    pub cognitive_removed: usize,
    pub halstead_bugs_added: f64,
    pub halstead_bugs_removed: f64,
    pub parts_touched: usize,
    pub product_files: usize,
    pub product_lines_added: usize,
    pub product_lines_deleted: usize,
}

impl ChangeSizeReport {
    #[must_use]
    pub fn net_product_lines(&self) -> isize {
        isize::try_from(self.product_lines_added).unwrap_or(isize::MAX)
            - isize::try_from(self.product_lines_deleted).unwrap_or(isize::MAX)
    }

    #[must_use]
    pub fn decision_points_delta(&self) -> isize {
        isize::try_from(self.decision_points_added).unwrap_or(isize::MAX)
            - isize::try_from(self.decision_points_removed).unwrap_or(isize::MAX)
    }

    #[must_use]
    pub fn cognitive_delta(&self) -> isize {
        isize::try_from(self.cognitive_added).unwrap_or(isize::MAX)
            - isize::try_from(self.cognitive_removed).unwrap_or(isize::MAX)
    }

    #[must_use]
    pub fn halstead_bugs_delta(&self) -> f64 {
        self.halstead_bugs_added - self.halstead_bugs_removed
    }

    #[must_use]
    pub fn is_net_negative_refactor(&self) -> bool {
        self.product_files > 0
            && self.net_product_lines() <= 0
            && self.decision_points_delta() <= 0
            && self.cognitive_delta() <= 0
            && self.halstead_bugs_delta() <= 1e-9
    }
}

fn replace_ceilings_change_section(text: &str, body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "[ceilings.change]" && !replaced {
            in_section = true;
            out.push(body.trim_end_matches('\n').to_owned());
            replaced = true;
            continue;
        }
        if in_section {
            if trimmed.starts_with('[') {
                in_section = false;
                out.push(String::new());
                out.push(line.to_owned());
            }
            continue;
        }
        out.push(line.to_owned());
    }
    if replaced {
        let mut rendered = out.join("\n");
        while rendered.ends_with('\n') {
            rendered.pop();
        }
        rendered.push('\n');
        rendered
    } else if text.trim().is_empty() {
        body.to_owned()
    } else {
        format!("{}\n\n{body}", text.trim_end_matches('\n'))
    }
}

/// Record `[ceilings.change]` complexity and breadth ceilings into `quality/thresholds.toml`.
///
/// # Errors
/// Returns a usage error string if no ceiling is provided or `halstead_bugs_delta` is negative,
/// or an I/O error if writing `quality/thresholds.toml` fails.
pub fn set_change_ceilings(root: &Path, opts: &SetCeilingsOptions) -> Result<GateOutcome, String> {
    if opts.decision_points.is_none()
        && opts.cognitive_delta.is_none()
        && opts.halstead_bugs_delta.is_none()
        && opts.architecture_parts.is_none()
    {
        return Err(String::from(
            "--set needs at least one ceiling (e.g. --decision-points N --architecture-parts N)",
        ));
    }
    if opts
        .halstead_bugs_delta
        .is_some_and(|v| !v.is_finite() || v < 0.0)
    {
        return Err(String::from(
            "halstead_bugs_delta must be a non-negative finite number",
        ));
    }

    let mut rows = vec![String::from("[ceilings.change]")];
    let mut items = Vec::new();
    if let Some(v) = opts.decision_points {
        rows.push(format!("decision_points = {v}"));
        items.push(format!("{v} decision points"));
    }
    if let Some(v) = opts.cognitive_delta {
        rows.push(format!("cognitive_delta = {v}"));
        items.push(format!("{v} cognitive delta"));
    }
    if let Some(v) = opts.halstead_bugs_delta {
        let formatted = if v.fract() == 0.0 {
            format!("{v:.1}")
        } else {
            format!("{v}")
        };
        rows.push(format!("halstead_bugs_delta = {formatted}"));
        items.push(format!("{formatted} halstead bugs delta"));
    }
    if let Some(v) = opts.architecture_parts {
        rows.push(format!("architecture_parts = {v}"));
        items.push(format!("{v} architecture parts"));
    }
    let mut body = rows.join("\n");
    body.push('\n');

    let path = root.join(THRESHOLDS_PATH);
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .map_err(|e| format!("failed to create dir: {e}"))?;
    let current = read_text_file(&path).unwrap_or_default();
    let updated = replace_ceilings_change_section(&current, &body);
    fs::write(&path, updated).map_err(|e| format!("failed to write {THRESHOLDS_PATH}: {e}"))?;

    Ok(GateOutcome {
        gate: String::from("change-size"),
        passed: true,
        lines: Vec::new(),
        summary: Some(format!(
            "change-size: ceilings recorded, {}",
            items.join(", ")
        )),
    })
}

/// Alias for [`set_change_ceilings`].
///
/// # Errors
/// Propagates validation and I/O errors from [`set_change_ceilings`].
pub fn run_change_size_set(root: &Path, opts: &SetCeilingsOptions) -> Result<GateOutcome, String> {
    set_change_ceilings(root, opts)
}

#[derive(Default)]
struct ChangeCeilings {
    decision_points: Option<usize>,
    cognitive_delta: Option<usize>,
    halstead_bugs_delta: Option<f64>,
    architecture_parts: Option<usize>,
}

impl ChangeCeilings {
    const fn recorded(&self) -> bool {
        self.decision_points.is_some()
            || self.cognitive_delta.is_some()
            || self.halstead_bugs_delta.is_some()
            || self.architecture_parts.is_some()
    }
}

fn parse_non_neg_usize(val: &TomlValue) -> Option<usize> {
    val.as_i64().and_then(|n| usize::try_from(n).ok())
}

fn parse_non_neg_f64(val: &TomlValue) -> Option<f64> {
    val.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

fn load_change_ceilings(root: &Path) -> (ChangeCeilings, Vec<String>) {
    let mut problems = Vec::new();
    let mut table: BTreeMap<String, TomlValue> = BTreeMap::new();
    if let Some(text) = read_text_file(&root.join(THRESHOLDS_PATH))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(change) = parsed
            .get("ceilings")
            .and_then(|v| v.get("change"))
            .and_then(TomlValue::as_table)
    {
        table.clone_from(change);
    }
    if table.is_empty()
        && let Some(text) = read_text_file(&root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(ceilings) = parsed.get("ceilings").and_then(TomlValue::as_table)
    {
        if let Some(change) = ceilings.get("change").and_then(TomlValue::as_table) {
            table.clone_from(change);
        }
        for key in [
            "decision_points",
            "cognitive_delta",
            "halstead_bugs_delta",
            "architecture_parts",
        ] {
            if !table.contains_key(key)
                && let Some(val) = ceilings.get(key)
            {
                table.insert(String::from(key), val.clone());
            }
        }
    }
    for key in ["decision_points", "cognitive_delta", "architecture_parts"] {
        if let Some(val) = table.get(key)
            && parse_non_neg_usize(val).is_none()
        {
            problems.push(format!(
                "ceilings.change.{key}: is not a non-negative integer"
            ));
        }
    }
    if let Some(val) = table.get("halstead_bugs_delta")
        && parse_non_neg_f64(val).is_none()
    {
        problems.push(String::from(
            "ceilings.change.halstead_bugs_delta: is not a non-negative number",
        ));
    }
    let ceilings = ChangeCeilings {
        decision_points: table.get("decision_points").and_then(parse_non_neg_usize),
        cognitive_delta: table.get("cognitive_delta").and_then(parse_non_neg_usize),
        halstead_bugs_delta: table.get("halstead_bugs_delta").and_then(parse_non_neg_f64),
        architecture_parts: table
            .get("architecture_parts")
            .and_then(parse_non_neg_usize),
    };
    (ceilings, problems)
}

fn strip_strings_and_comments(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'"' | b'\'' | b'`') {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
        } else if b == b'#' || (b == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            break;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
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

fn has_single_colon_after(bytes: &[u8], start: usize) -> bool {
    let mut idx = start;
    while idx < bytes.len() {
        if bytes[idx] == b':' {
            let prev_colon = idx > 0 && bytes[idx - 1] == b':';
            let next_colon = bytes.get(idx + 1) == Some(&b':');
            if !prev_colon && !next_colon {
                return true;
            }
            idx += 2;
        } else {
            idx += 1;
        }
    }
    false
}

fn is_ternary_question(bytes: &[u8], q_idx: usize) -> bool {
    let next = bytes.get(q_idx + 1).copied();
    if matches!(
        next,
        None | Some(b';' | b',' | b')' | b'}' | b']' | b'.' | b'?')
    ) {
        return false;
    }
    has_single_colon_after(bytes, q_idx + 1)
}

#[must_use]
pub fn count_decision_points(line: &str) -> usize {
    let cleaned = strip_strings_and_comments(line);
    let bytes = cleaned.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i < bytes.len() {
        if (bytes[i] == b'&' && bytes.get(i + 1) == Some(&b'&'))
            || (bytes[i] == b'|' && bytes.get(i + 1) == Some(&b'|'))
        {
            count += 1;
            i += 2;
        } else if bytes[i] == b'?' {
            if bytes.get(i + 1) == Some(&b'?') {
                count += 1;
                i += 2;
            } else {
                if is_ternary_question(bytes, i) {
                    count += 1;
                }
                i += 1;
            }
        } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &cleaned[start..i];
            if matches!(
                word,
                "if" | "elif" | "for" | "while" | "match" | "case" | "catch" | "except"
            ) {
                count += 1;
            }
        } else {
            i += 1;
        }
    }
    count
}

fn leading_indent_nesting(line: &str) -> usize {
    let mut spaces = 0usize;
    let mut tabs = 0usize;
    for b in line.bytes() {
        if b == b' ' {
            spaces += 1;
        } else if b == b'\t' {
            tabs += 1;
        } else {
            break;
        }
    }
    (tabs + spaces / 4).saturating_sub(1)
}

fn measure_cognitive_on_lines(lines: &[&str]) -> usize {
    let mut total = 0usize;
    let mut brace_stack: Vec<bool> = Vec::new();
    let base_nesting = lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .map_or(0, |l| leading_indent_nesting(l));
    for raw in lines {
        let cleaned = strip_strings_and_comments(raw);
        if cleaned.trim().is_empty() {
            continue;
        }
        let bytes = cleaned.as_bytes();
        let mut active_control = base_nesting + brace_stack.iter().filter(|&&c| c).count();
        let mut pending_control_brace = false;
        let mut last_bool_op: Option<u8> = None;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'&' && bytes.get(i + 1) == Some(&b'&') {
                if last_bool_op != Some(b'&') {
                    total += 1;
                    last_bool_op = Some(b'&');
                }
                i += 2;
            } else if bytes[i] == b'|' && bytes.get(i + 1) == Some(&b'|') {
                if last_bool_op != Some(b'|') {
                    total += 1;
                    last_bool_op = Some(b'|');
                }
                i += 2;
            } else if bytes[i] == b'?' {
                if bytes.get(i + 1) == Some(&b'?') {
                    total += 1;
                    i += 2;
                } else {
                    if is_ternary_question(bytes, i) {
                        total += 1 + active_control;
                    }
                    i += 1;
                }
            } else if bytes[i] == b'{' {
                brace_stack.push(pending_control_brace);
                pending_control_brace = false;
                active_control = base_nesting + brace_stack.iter().filter(|&&c| c).count();
                last_bool_op = None;
                i += 1;
            } else if bytes[i] == b'}' {
                let _ = brace_stack.pop();
                active_control = base_nesting + brace_stack.iter().filter(|&&c| c).count();
                last_bool_op = None;
                i += 1;
            } else if bytes[i] == b';' {
                last_bool_op = None;
                i += 1;
            } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &cleaned[start..i];
                if matches!(
                    word,
                    "if" | "for" | "while" | "loop" | "match" | "catch" | "except"
                ) {
                    let eff_depth = if brace_stack.is_empty() {
                        leading_indent_nesting(raw)
                    } else {
                        active_control
                    };
                    total += 1 + eff_depth;
                    pending_control_brace = true;
                } else if matches!(word, "else" | "elif") {
                    total += 1;
                    pending_control_brace = true;
                }
            } else {
                i += 1;
            }
        }
    }
    total
}

fn is_halstead_keyword_operator(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "elif"
            | "match"
            | "case"
            | "for"
            | "while"
            | "loop"
            | "return"
            | "break"
            | "continue"
            | "let"
            | "mut"
            | "const"
            | "fn"
            | "def"
            | "function"
            | "pub"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "use"
            | "import"
            | "from"
            | "try"
            | "catch"
            | "except"
            | "await"
            | "async"
            | "in"
            | "as"
    )
}

fn collect_halstead_tokens_on_line(
    line: &str,
    operators: &mut BTreeSet<String>,
    operands: &mut BTreeSet<String>,
    n1_total: &mut usize,
    n2_total: &mut usize,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || matches!(b, b')' | b']' | b'}') {
            i += 1;
        } else if b == b'#' || (b == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            break;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else if matches!(b, b'"' | b'\'' | b'`') {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            let end = i.min(bytes.len());
            operands.insert(line[start..end].to_owned());
            *n2_total += 1;
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if is_halstead_keyword_operator(word) {
                operators.insert(word.to_owned());
                *n1_total += 1;
            } else {
                operands.insert(word.to_owned());
                *n2_total += 1;
            }
        } else if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            operands.insert(line[start..i].to_owned());
            *n2_total += 1;
        } else {
            let two = bytes.get(i + 1).copied();
            let op_len = if let Some(next) = two
                && matches!(
                    (b, next),
                    (b'&', b'&')
                        | (b'|', b'|')
                        | (b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/', b'=')
                        | (b'=' | b'-' | b'>', b'>')
                        | (b':', b':')
                        | (b'?', b'?')
                        | (b'<', b'<')
                ) {
                2
            } else {
                line[i..].chars().next().map_or(1, char::len_utf8)
            };
            operators.insert(line[i..i + op_len].to_owned());
            *n1_total += 1;
            i += op_len;
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn measure_halstead_bugs_on_lines(lines: &[&str]) -> f64 {
    let mut operators = BTreeSet::new();
    let mut operands = BTreeSet::new();
    let mut n1_total = 0usize;
    let mut n2_total = 0usize;
    for line in lines {
        collect_halstead_tokens_on_line(
            line,
            &mut operators,
            &mut operands,
            &mut n1_total,
            &mut n2_total,
        );
    }
    let vocab = operators.len() + operands.len();
    let length = n1_total + n2_total;
    if vocab <= 1 || length == 0 {
        return 0.0;
    }
    let volume = (length as f64) * (vocab as f64).log2();
    volume / HALSTEAD_BUGS_DIVISOR
}

fn parse_binding_test_and_generated(binding: &str) -> (Vec<String>, Vec<String>) {
    let Some(section) = markdown_section(binding, "## Test paths") else {
        return (Vec::new(), Vec::new());
    };
    let bullets = markdown_bullets(&section);
    let extract_list = |key: &str| -> Vec<String> {
        bullets
            .get(key)
            .filter(|v| {
                let plain = v.trim_matches(|c| c == '`' || c == ' ');
                !v.starts_with('<') && !plain.to_ascii_lowercase().starts_with("none:")
            })
            .map(|v| extract_backticks(v))
            .unwrap_or_default()
    };
    (extract_list("Tests"), extract_list("Generated"))
}

fn parse_architecture_parts(root: &Path, binding: Option<&str>) -> Vec<Vec<String>> {
    if let Some(doc) = binding
        && let Some(section) = markdown_section(doc, "## Architecture")
        && let Some(table) = markdown_tables(&section).into_iter().next()
    {
        let parts: Vec<Vec<String>> = table
            .rows
            .iter()
            .filter_map(|row| row.get(1))
            .map(|cell| extract_backticks(cell))
            .filter(|globs| !globs.is_empty())
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    if let Some(text) = read_text_file(&root.join(CONFIG_FILENAME))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(parts_arr) = parsed
            .get("architecture")
            .and_then(|v| v.get("part"))
            .and_then(TomlValue::as_array)
    {
        return parts_arr
            .iter()
            .filter_map(TomlValue::as_table)
            .filter_map(|t| t.get("paths").and_then(TomlValue::as_string_list))
            .filter(|g| !g.is_empty())
            .collect();
    }
    Vec::new()
}

fn binding_is_deployed(root: &Path, binding: Option<&str>) -> bool {
    if let Some(doc) = binding
        && crate::triggers::parse_life_events(doc).contains("deployed")
    {
        return true;
    }
    read_text_file(&root.join(CONFIG_FILENAME))
        .and_then(|t| parse_toml(&t).ok())
        .and_then(|p| {
            p.get("project")
                .and_then(|v| v.get("lifecycle"))
                .and_then(TomlValue::as_str)
                .map(|s| s == "deployed")
        })
        .unwrap_or(false)
}

fn is_skipped_path(path: &str, generated: &[String]) -> bool {
    let records: Vec<String> = RECORD_GLOBS.iter().map(|&s| String::from(s)).collect();
    matches_any(path, &records) || matches_any(path, generated)
}

fn accumulate_block_metrics(
    lines: &[String],
    dp_out: &mut usize,
    cog_out: &mut usize,
    halstead_out: &mut f64,
) {
    if lines.is_empty() {
        return;
    }
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    *dp_out += refs.iter().map(|l| count_decision_points(l)).sum::<usize>();
    *cog_out += measure_cognitive_on_lines(&refs);
    *halstead_out += measure_halstead_bugs_on_lines(&refs);
}

fn accumulate_tracked_diff_metrics(
    root: &Path,
    base: &str,
    tracked_product: &BTreeSet<String>,
    report: &mut ChangeSizeReport,
) {
    if tracked_product.is_empty() {
        return;
    }
    let diff = git_raw(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "-U0",
            "--find-renames",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
        ],
    )
    .unwrap_or_default();
    let mut old_path: Option<String> = None;
    let mut new_path: Option<String> = None;
    let mut active = false;
    let mut file_added: Vec<String> = Vec::new();
    let mut file_removed: Vec<String> = Vec::new();

    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            accumulate_block_metrics(
                &file_added,
                &mut report.decision_points_added,
                &mut report.cognitive_added,
                &mut report.halstead_bugs_added,
            );
            accumulate_block_metrics(
                &file_removed,
                &mut report.decision_points_removed,
                &mut report.cognitive_removed,
                &mut report.halstead_bugs_removed,
            );
            file_added.clear();
            file_removed.clear();
            old_path = None;
            new_path = None;
            active = false;
        } else if line.starts_with("@@ ") {
            let target = new_path.as_deref().or(old_path.as_deref());
            active = target.is_some_and(|t| tracked_product.contains(t));
        } else if active && let Some(text) = line.strip_prefix('+') {
            file_added.push(text.to_owned());
        } else if active && let Some(text) = line.strip_prefix('-') {
            file_removed.push(text.to_owned());
        } else if !active && let Some(rest) = line.strip_prefix("--- a/") {
            old_path = Some(rest.to_owned());
        } else if !active && let Some(rest) = line.strip_prefix("+++ b/") {
            new_path = Some(rest.to_owned());
        }
    }
    accumulate_block_metrics(
        &file_added,
        &mut report.decision_points_added,
        &mut report.cognitive_added,
        &mut report.halstead_bugs_added,
    );
    accumulate_block_metrics(
        &file_removed,
        &mut report.decision_points_removed,
        &mut report.cognitive_removed,
        &mut report.halstead_bugs_removed,
    );
}

fn measure_change_size(root: &Path, base: &str, binding: Option<&str>) -> ChangeSizeReport {
    let (test_globs, generated_globs) = binding
        .map(parse_binding_test_and_generated)
        .unwrap_or_default();
    let numstat =
        git_raw(root, &["diff", "--numstat", "--find-renames", "-z", base]).unwrap_or_default();
    let mut fields = numstat.split('\0');
    let mut report = ChangeSizeReport::default();
    let mut tracked_product = BTreeSet::new();
    let mut all_product = BTreeSet::new();

    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            break;
        }
        let mut split = entry.splitn(3, '\t');
        let added_s = split.next().unwrap_or("0");
        let deleted_s = split.next().unwrap_or("0");
        let path_part = split.next().unwrap_or("");
        let (old, path) = if path_part.is_empty() {
            let old = fields.next().unwrap_or("");
            let new = fields.next().unwrap_or("");
            (Some(old), new)
        } else {
            (None, path_part)
        };
        if is_skipped_path(path, &generated_globs)
            && old.is_none_or(|o| is_skipped_path(o, &generated_globs))
        {
            continue;
        }
        if matches_any(path, &test_globs) {
            continue;
        }
        report.product_files += 1;
        report.product_lines_added += added_s.parse::<usize>().unwrap_or(0);
        report.product_lines_deleted += deleted_s.parse::<usize>().unwrap_or(0);
        tracked_product.insert(path.to_owned());
        all_product.insert(path.to_owned());
    }

    let untracked = git_raw(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            ":/",
        ],
    )
    .unwrap_or_default();
    for path in split_nul(&untracked) {
        if is_skipped_path(&path, &generated_globs) || matches_any(&path, &test_globs) {
            continue;
        }
        let lines: Vec<String> = read_text_file(&root.join(&path))
            .map(|t| t.lines().map(String::from).collect())
            .unwrap_or_default();
        report.product_files += 1;
        report.product_lines_added += lines.len();
        accumulate_block_metrics(
            &lines,
            &mut report.decision_points_added,
            &mut report.cognitive_added,
            &mut report.halstead_bugs_added,
        );
        all_product.insert(path);
    }

    accumulate_tracked_diff_metrics(root, base, &tracked_product, &mut report);

    let parts = parse_architecture_parts(root, binding);
    report.parts_touched = parts
        .iter()
        .filter(|globs| all_product.iter().any(|p| matches_any(p, globs)))
        .count();

    report
}

fn describe_size(size: &ChangeSizeReport, limits: &ChangeCeilings) -> String {
    let dp_cap = limits
        .decision_points
        .map_or_else(|| String::from("no ceiling"), |c| format!("ceiling {c}"));
    let cog_cap = limits
        .cognitive_delta
        .map_or_else(|| String::from("no ceiling"), |c| format!("ceiling {c}"));
    let hb_cap = limits
        .halstead_bugs_delta
        .map_or_else(|| String::from("no ceiling"), |c| format!("ceiling {c:.3}"));
    let parts_cap = limits
        .architecture_parts
        .map_or_else(|| String::from("no ceiling"), |c| format!("ceiling {c}"));
    format!(
        "change-size: {} decision points added (delta {:+}) ({dp_cap}), cognitive delta {:+} ({cog_cap}), halstead bugs delta {:+.3} ({hb_cap}), {} architecture parts touched ({parts_cap})",
        size.decision_points_added,
        size.decision_points_delta(),
        size.cognitive_delta(),
        size.halstead_bugs_delta(),
        size.parts_touched,
    )
}

fn push_ceiling_violation(
    msg: String,
    strict: bool,
    hard_problems: &mut Vec<String>,
    lines: &mut Vec<String>,
) {
    if strict {
        hard_problems.push(msg);
    } else {
        lines.push(format!(
            "change-size: warning: {msg}; passes green, escalates to merge: owner (ADR 0124)"
        ));
    }
}

fn evaluate_change_ceilings(
    size: &ChangeSizeReport,
    limits: &ChangeCeilings,
    deployed: bool,
    strict: bool,
    base: &str,
    mut lines: Vec<String>,
) -> GateOutcome {
    if !deployed {
        lines.push(String::from(
            "change-size: pre-deployed (no life:deployed in binding); size reported only",
        ));
        return GateOutcome {
            gate: String::from("change-size"),
            passed: true,
            lines,
            summary: None,
        };
    }
    let mut hard_problems = Vec::new();
    if let Some(cap) = limits.decision_points
        && size.decision_points_added > cap
    {
        push_ceiling_violation(
            format!(
                "decision points: {} added, over autonomous ceiling {cap}",
                size.decision_points_added
            ),
            strict,
            &mut hard_problems,
            &mut lines,
        );
    }
    let cog_delta_pos = usize::try_from(size.cognitive_delta().max(0)).unwrap_or(0);
    if let Some(cap) = limits.cognitive_delta
        && cog_delta_pos > cap
    {
        push_ceiling_violation(
            format!("cognitive delta: +{cog_delta_pos}, over autonomous ceiling {cap}"),
            strict,
            &mut hard_problems,
            &mut lines,
        );
    }
    if let Some(cap) = limits.halstead_bugs_delta
        && size.halstead_bugs_delta() > cap
    {
        push_ceiling_violation(
            format!(
                "halstead bugs delta: {:+.3}, over autonomous ceiling {cap:.3}",
                size.halstead_bugs_delta()
            ),
            strict,
            &mut hard_problems,
            &mut lines,
        );
    }
    if let Some(cap) = limits.architecture_parts
        && size.parts_touched > cap
    {
        push_ceiling_violation(
            format!(
                "architecture parts: {} touched, over autonomous ceiling {cap}",
                size.parts_touched
            ),
            strict,
            &mut hard_problems,
            &mut lines,
        );
    }
    let mut outcome = GateOutcome::report("change-size", hard_problems, Some(base));
    lines.extend(outcome.lines);
    outcome.lines = lines;
    outcome
}

#[must_use]
pub fn evaluate_change_size(
    root: &Path,
    options: &ChangeSizeOptions,
) -> (ChangeSizeReport, GateOutcome) {
    let (limits, config_problems) = load_change_ceilings(root);
    if !config_problems.is_empty() {
        return (
            ChangeSizeReport::default(),
            GateOutcome::report("change-size", config_problems, None),
        );
    }
    let Some(base) = base_commit(root, options.base.as_deref()) else {
        return (
            ChangeSizeReport::default(),
            GateOutcome {
                gate: String::from("change-size"),
                passed: true,
                lines: Vec::new(),
                summary: Some(String::from("change-size: no base commit yet")),
            },
        );
    };
    let binding =
        git_show(root, &base, BINDING_PATH).or_else(|| read_text_file(&root.join(BINDING_PATH)));
    let size = measure_change_size(root, &base, binding.as_deref());
    let mut lines = vec![describe_size(&size, &limits)];
    if !limits.recorded() {
        lines.push(String::from(
            "change-size: no ceiling recorded in quality/thresholds.toml or ratchet.toml",
        ));
        return (
            size,
            GateOutcome {
                gate: String::from("change-size"),
                passed: true,
                lines,
                summary: None,
            },
        );
    }
    let subjects = commit_subjects(root, &base, "HEAD");
    if !subjects.is_empty() && subjects.iter().all(|s| s.starts_with(ADOPTION_PREFIX)) {
        lines.push(String::from(
            "change-size: the adoption commit is exempt; carry the size in the PR's Criticism",
        ));
        return (
            size,
            GateOutcome {
                gate: String::from("change-size"),
                passed: true,
                lines,
                summary: None,
            },
        );
    }
    if size.is_net_negative_refactor() {
        lines.push(format!(
            "change-size: net-negative refactor ({:+} decision points, {:+} cognitive delta, {:+.3} halstead bugs delta); exempt",
            size.decision_points_delta(),
            size.cognitive_delta(),
            size.halstead_bugs_delta()
        ));
        return (
            size,
            GateOutcome {
                gate: String::from("change-size"),
                passed: true,
                lines,
                summary: None,
            },
        );
    }
    let deployed = options.enforce_pre_deployed || binding_is_deployed(root, binding.as_deref());
    let outcome = evaluate_change_ceilings(&size, &limits, deployed, options.strict, &base, lines);
    (size, outcome)
}

#[must_use]
pub fn run_change_size(root: &Path, options: &ChangeSizeOptions) -> GateOutcome {
    evaluate_change_size(root, options).1
}
